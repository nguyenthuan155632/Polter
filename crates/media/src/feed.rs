//! Frame hand-off shared by every capture backend: key frame requests, re-pushes of the last
//! picture after encoder drops, settle ("polish") re-pushes after motion stops, and the first
//! picture repeated while the viewer has not painted yet. Everything here runs on the capture
//! queue.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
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

/// How long before a switch a captured picture is still taken as one of the old source.
#[cfg_attr(
    not(target_os = "macos"),
    expect(dead_code, reason = "only the macOS capture follows windows")
)]
const STALE_WINDOW_NS: i64 = 2_000_000_000;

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
    /// The next picture is the first of a new source: it is polished like the end of motion,
    /// so an idle source reaches full quality without changing.
    pub(crate) first_after_switch: bool,
    /// Pictures captured before this host time belong to the source left behind.
    stale_before_ns: i64,
    /// Pictures were lost since the last key frame (capture or encoder), so the next switch
    /// needs a key frame even at the same size.
    frames_lost: bool,
}

impl QueueState {
    fn disarm_polish_timer(&mut self) {
        self.polish_timer = None;
        self.polish_left = 0;
    }

    /// Whether a picture captured at `stamp_ns` (host time) is from the source left behind.
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "only the macOS capture follows windows")
    )]
    pub(crate) fn is_stale(&self, stamp_ns: i64) -> bool {
        // Only just before the switch: a stamp far off is not read as a host time.
        stamp_ns < self.stale_before_ns && self.stale_before_ns - stamp_ns < STALE_WINDOW_NS
    }

    /// Notes that pictures were lost: the next switch sends a key frame.
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "only the macOS capture follows windows")
    )]
    pub(crate) fn note_lost(&mut self) {
        self.frames_lost = true;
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

/// How much the captured content changes, readable from any thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct ContentPace {
    /// Captured pictures with new content so far (re-pushes not counted).
    pub(crate) pictures: u64,
    /// Host time of the latest one; 0 before the first.
    pub(crate) latest_ns: i64,
}

/// The frame pipeline between a capture backend and the transport.
pub(crate) struct FrameQueue {
    weak_self: Weak<FrameQueue>,
    transport: Arc<dyn MediaTransportSession>,
    queue: SerialQueue,
    q: Mutex<QueueState>,
    pictures: AtomicU64,
    latest_picture_ns: AtomicI64,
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
                first_after_switch: false,
                stale_before_ns: 0,
                frames_lost: false,
            }),
            pictures: AtomicU64::new(0),
            latest_picture_ns: AtomicI64::new(0),
        })
    }

    /// How much the content changes, for the size ladder.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn content_pace(&self) -> ContentPace {
        ContentPace {
            pictures: self.pictures.load(Ordering::Relaxed),
            latest_ns: self.latest_picture_ns.load(Ordering::Relaxed),
        }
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

    /// Source switch: new rate, no buffered pictures, pictures captured from now on only, the
    /// first new picture polished. With `key_frame` (or after lost pictures) the next frame is a
    /// key frame; without, the encoder carries on (a native tab of the same size).
    ///
    /// Queued without waiting: it runs on the capture queue before any frame of the new source,
    /// which arrives there after the filter change is asked for.
    pub(crate) fn reset_for_switch(&self, fps: i64, key_frame: bool) {
        let from_ns = monotonic_host_ns();
        self.with_state(false, move |_, q| {
            q.queue_rate = fps.max(1);
            q.motion_cadence_ms = 0;
            q.forget_pictures();
            q.intra_requested = q.intra_requested || key_frame || q.frames_lost;
            q.first_after_switch = true;
            q.stale_before_ns = from_ns;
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
        self.with_state(false, |this, q| {
            q.frames_lost = true;
            this.note_frame_dropped(q);
        });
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
        q.frames_lost = true;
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
        if force_key_frame {
            q.frames_lost = false;
        }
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
        self.pictures.fetch_add(1, Ordering::Relaxed);
        self.latest_picture_ns
            .store(q.content_host_stamp, Ordering::Relaxed);
        q.was_moving = is_moving;
        q.latest_image = Some(image.clone());
        q.resend_timer = None;
        q.winding_down = false;
        self.transport.set_post_stop_settle(false);
        q.resend_budget = policy::RESEND_LIMIT;
        let first_after_switch = std::mem::take(&mut q.first_after_switch);
        if is_moving || first_after_switch {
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::error::MediaError;
    use crate::limits::CaptureLimits;
    use crate::transport::{
        Callback, DataCallback, LabelCallback, MediaTransportAnswerResult,
        MediaTransportOfferOptions, MediaTransportSessionSnapshot, StatsMap,
    };
    use objc2_core_foundation::CFRetained;
    use objc2_core_video::{kCVPixelFormatType_32BGRA, CVPixelBuffer, CVPixelBufferCreate};
    use std::ptr::NonNull;
    use std::time::Duration;

    /// One frame handed to the encoder.
    #[derive(Debug, Clone, PartialEq)]
    struct Pushed {
        width: usize,
        key: bool,
        settle: bool,
    }

    /// A transport that records what reaches the encoder.
    #[derive(Default)]
    struct Encoder {
        settle: Mutex<bool>,
        pushed: Mutex<Vec<Pushed>>,
    }

    impl MediaTransportSession for Encoder {
        fn has_audio(&self) -> bool {
            false
        }
        fn set_on_connected(&self, _callback: Option<Callback>) {}
        fn set_on_disconnected(&self, _callback: Option<Callback>) {}
        fn set_on_data_channel_open(&self, _callback: Option<LabelCallback>) {}
        fn set_on_data_channel_message(&self, _callback: Option<DataCallback>) {}
        fn set_on_frame_dropped(&self, _callback: Option<Callback>) {}
        fn set_on_keyframe_request(&self, _callback: Option<Callback>) {}
        fn negotiate_offer(
            &self,
            _options: &MediaTransportOfferOptions,
            _on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
        ) -> Result<MediaTransportAnswerResult, MediaError> {
            Err(MediaError::SessionClosed)
        }
        fn renegotiate_audio(&self, _offer_sdp: &str) -> Result<Option<String>, MediaError> {
            Ok(None)
        }
        fn update_stream(&self, _max: Option<i64>, _update: bool, _fps: Option<i64>) -> bool {
            true
        }
        fn send_data_channel_text(&self, _text: &str) -> bool {
            true
        }
        fn snapshot(&self) -> MediaTransportSessionSnapshot {
            unreachable!()
        }
        fn stats(&self, _include_extended: bool) -> StatsMap {
            StatsMap::new()
        }
        fn close(&self) {}
        fn push_video_frame(&self, image: &PixelBuffer, _timestamp_ns: i64, key: bool) {
            let settle = *lock(&self.settle);
            lock(&self.pushed).push(Pushed {
                width: image.width(),
                key,
                settle,
            });
        }
        fn push_audio_pcm(&self, _interleaved_i16: &[i16], _host_time: u64) {}
        fn set_post_stop_settle(&self, active: bool) {
            *lock(&self.settle) = active;
        }
    }

    /// A picture `width` pixels wide (the width tells pictures apart in the record).
    fn picture(width: usize) -> PixelBuffer {
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: valid size and format; `out` receives a +1 buffer.
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                width,
                64,
                kCVPixelFormatType_32BGRA,
                None,
                NonNull::from(&mut out),
            )
        };
        assert_eq!(status, 0);
        // SAFETY: a created buffer, owned from here.
        PixelBuffer::new(unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) })
    }

    fn rig() -> (Arc<FrameQueue>, Arc<Encoder>) {
        let encoder = Arc::new(Encoder::default());
        (FrameQueue::new(encoder.clone()), encoder)
    }

    /// A captured picture arrives on the capture queue at host time `at_ns`.
    fn capture(frames: &FrameQueue, image: PixelBuffer, at_ns: i64) {
        frames.with_state(true, move |this, q| {
            if !q.is_stale(at_ns) {
                this.ingest_frame(q, image, at_ns, false);
            }
        });
    }

    fn pushed(encoder: &Encoder) -> Vec<Pushed> {
        lock(&encoder.pushed).clone()
    }

    fn settle(frames: &FrameQueue) {
        frames.with_state(true, |_, _| {});
    }

    fn opened(width: usize) -> (Arc<FrameQueue>, Arc<Encoder>) {
        let (frames, encoder) = rig();
        frames.clear_frame_state();
        capture(&frames, picture(width), monotonic_host_ns());
        assert!(pushed(&encoder)[0].key, "a stream opens with a key frame");
        std::thread::sleep(Duration::from_millis(5));
        lock(&encoder.pushed).clear();
        (frames, encoder)
    }

    #[test]
    fn a_same_size_tab_carries_on_without_a_key_frame() {
        let (frames, encoder) = opened(100);
        frames.reset_for_switch(60, false);
        capture(&frames, picture(101), monotonic_host_ns());
        settle(&frames);
        assert_eq!(
            pushed(&encoder)[0],
            Pushed {
                width: 101,
                key: false,
                settle: false
            }
        );
    }

    #[test]
    fn a_tab_of_another_size_or_after_lost_pictures_gets_a_key_frame() {
        let (frames, encoder) = opened(100);
        frames.reset_for_switch(60, true);
        capture(&frames, picture(120), monotonic_host_ns());
        settle(&frames);
        assert!(pushed(&encoder)[0].key);

        // The encoder dropped a picture since the last key frame: the next switch needs one.
        let (frames, encoder) = opened(100);
        frames.count_skip();
        frames.reset_for_switch(60, false);
        capture(&frames, picture(101), monotonic_host_ns());
        settle(&frames);
        let first_new = pushed(&encoder)
            .into_iter()
            .find(|p| p.width == 101)
            .unwrap();
        assert!(first_new.key);
    }

    #[test]
    fn a_viewer_request_right_after_a_move_is_a_key_frame() {
        let (frames, encoder) = opened(100);
        frames.reset_for_switch(60, false);
        // Before the new tab's first picture: that picture becomes the key frame.
        frames.request_keyframe();
        capture(&frames, picture(101), monotonic_host_ns());
        settle(&frames);
        assert_eq!(pushed(&encoder)[0].width, 101);
        assert!(pushed(&encoder)[0].key);
        // After it: the new tab's picture is sent again as one, never the old tab's.
        lock(&encoder.pushed).clear();
        frames.request_keyframe();
        settle(&frames);
        assert_eq!(
            pushed(&encoder)[0],
            Pushed {
                width: 101,
                key: true,
                settle: false
            }
        );
    }

    #[test]
    fn an_idle_tab_is_polished_to_full_quality_without_changing() {
        let (frames, encoder) = opened(100);
        // The old tab was idle long ago; the new one shows one picture and stays idle.
        std::thread::sleep(Duration::from_millis(350));
        frames.reset_for_switch(60, false);
        capture(&frames, picture(101), monotonic_host_ns());
        std::thread::sleep(Duration::from_millis(250));
        settle(&frames);
        let after: Vec<Pushed> = pushed(&encoder);
        assert!(after.iter().all(|p| p.width == 101));
        assert!(
            after.iter().skip(1).filter(|p| p.settle && !p.key).count() >= 2,
            "settle re-pushes follow the first picture: {after:?}"
        );
    }

    #[test]
    fn pictures_of_the_old_tab_are_dropped_after_the_switch() {
        let (frames, encoder) = opened(100);
        let before = monotonic_host_ns();
        std::thread::sleep(Duration::from_millis(2));
        frames.reset_for_switch(60, false);
        // Captured before the switch, delivered after it.
        capture(&frames, picture(100), before);
        capture(&frames, picture(101), monotonic_host_ns());
        settle(&frames);
        assert_eq!(pushed(&encoder)[0].width, 101);
        assert!(pushed(&encoder).iter().all(|p| p.width == 101));
        // A stamp far from the host clock is not taken for an old picture.
        frames.with_state(true, |_, q| assert!(!q.is_stale(5)));
    }
}
