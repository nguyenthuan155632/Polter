//! ScreenCaptureKit display capture: stream setup and reconfiguration, frame delivery on the
//! capture queue, idle/settle re-pushes and dropped-frame retries.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use block2::RcBlock;
use dispatch2::{
    DispatchObject, DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained,
    DispatchSource, DispatchTime,
};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, AnyThread, DefinedClass};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, kCGDisplayStreamYCbCrMatrix_ITU_R_709_2, CGDisplayMode,
};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeRoundingMethod};
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoDisplayTime, SCStreamFrameInfoStatus, SCStreamOutput,
    SCStreamOutputType,
};

use crate::cf::first_attachment;
use crate::clock::{host_time_ms_from_system_units, monotonic_host_ns};
use crate::error::MediaError;
use crate::limits::{even_display_size, fit_pixels, CaptureLimits};
use crate::pixel::PixelBuffer;
use crate::policy;
use crate::trace::FrameJournal;
use crate::transport::{Callback, MediaTransportSession};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Moves a framework object between threads.
struct SendBox<T>(T);
// SAFETY: Only used for immutable ScreenCaptureKit snapshots (shareable content) handed from the
// completion-handler thread to the waiting thread, which then owns them exclusively.
unsafe impl<T> Send for SendBox<T> {}

fn system_error(error: &NSError) -> MediaError {
    MediaError::System(error.localizedDescription().to_string())
}

/// Runs an asynchronous ScreenCaptureKit call and waits for its completion handler.
fn wait_for_completion(
    start: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>),
) -> Result<(), MediaError> {
    let (tx, rx) = mpsc::channel::<Result<(), MediaError>>();
    let block = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: ScreenCaptureKit passes a valid error or null.
        let result = match unsafe { error.as_ref() } {
            Some(error) => Err(system_error(error)),
            None => Ok(()),
        };
        let _ = tx.send(result);
    });
    start(&block);
    drop(block);
    rx.recv().unwrap_or_else(|_| {
        Err(MediaError::Message(
            "Completion handler was not called.".into(),
        ))
    })
}

/// Current shareable content (on-screen windows only, desktop windows included).
fn shareable_content() -> Result<Retained<SCShareableContent>, MediaError> {
    type Delivery = Result<SendBox<Retained<SCShareableContent>>, MediaError>;
    let (tx, rx) = mpsc::channel::<Delivery>();
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes valid objects or null; retaining keeps them alive.
            let result = match (unsafe { Retained::retain(content) }, unsafe {
                error.as_ref()
            }) {
                (_, Some(error)) => Err(system_error(error)),
                (Some(content), None) => Ok(SendBox(content)),
                (None, None) => Err(MediaError::Message("No shareable content.".into())),
            };
            let _ = tx.send(result);
        },
    );
    // SAFETY: The block matches the completion handler signature.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, true, &block,
        );
    }
    drop(block);
    match rx.recv() {
        Ok(result) => result.map(|boxed| boxed.0),
        Err(_) => Err(MediaError::Message(
            "Completion handler was not called.".into(),
        )),
    }
}

fn find_display(content: &SCShareableContent, display_id: u32) -> Option<Retained<SCDisplay>> {
    // SAFETY: Reading the immutable display list.
    let displays = unsafe { content.displays() };
    displays
        .iter()
        // SAFETY: Reading an immutable property.
        .find(|display| unsafe { display.displayID() } == display_id)
}

fn display_filter(display: &SCDisplay) -> Retained<SCContentFilter> {
    let none: Retained<NSArray<objc2_screen_capture_kit::SCWindow>> = NSArray::new();
    // SAFETY: A display with an empty exclusion list is a valid filter.
    unsafe {
        SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), display, &none)
    }
}

/// Native even pixel size of the filtered display.
fn pixel_extent(display: &SCDisplay, filter: &SCContentFilter, display_id: u32) -> (i64, i64) {
    let (width, height) = if objc2::available!(macos = 14.0) {
        // SAFETY: Reading immutable filter geometry (macOS 14+).
        let (rect, scale) = unsafe { (filter.contentRect(), filter.pointPixelScale()) };
        (
            rect.size.width * f64::from(scale),
            rect.size.height * f64::from(scale),
        )
    } else if let Some(mode) = objc2_core_graphics::CGDisplayCopyDisplayMode(display_id) {
        (
            CGDisplayMode::pixel_width(Some(&mode)) as f64,
            CGDisplayMode::pixel_height(Some(&mode)) as f64,
        )
    } else {
        // SAFETY: Reading immutable display properties.
        unsafe { (display.width() as f64, display.height() as f64) }
    };
    even_display_size(width, height)
}

fn shortest_interval(fps: i64) -> CMTime {
    let clamped = fps.max(1);
    // SAFETY: CMTimeMake only builds a value.
    unsafe { CMTime::new(85, (clamped * 100) as i32) }
}

/// A ScreenCaptureKit stream, shareable between threads.
#[derive(Clone)]
pub struct CaptureStream(Retained<SCStream>);

// SAFETY: SCStream is internally synchronized; the capture code only calls its asynchronous
// control methods (start/stop/update/add/remove output), which ScreenCaptureKit accepts from any
// thread.
unsafe impl Send for CaptureStream {}
// SAFETY: See `Send`.
unsafe impl Sync for CaptureStream {}

impl CaptureStream {
    fn id(&self) -> usize {
        Retained::as_ptr(&self.0) as usize
    }

    /// Starts capturing and waits for ScreenCaptureKit to confirm.
    pub fn begin_feed(&self) -> Result<(), MediaError> {
        // SAFETY: The block matches the completion handler signature.
        wait_for_completion(|block| unsafe {
            self.0.startCaptureWithCompletionHandler(Some(block))
        })
    }

    /// Stops capturing and waits for ScreenCaptureKit to confirm.
    pub fn end_feed(&self) -> Result<(), MediaError> {
        // SAFETY: The block matches the completion handler signature.
        wait_for_completion(|block| unsafe { self.0.stopCaptureWithCompletionHandler(Some(block)) })
    }

    fn apply_config(&self, config: &ConfigHandle) -> Result<(), MediaError> {
        // SAFETY: The block matches the completion handler signature.
        wait_for_completion(|block| unsafe {
            self.0
                .updateConfiguration_completionHandler(&config.0, Some(block))
        })
    }

    fn swap_filter(&self, filter: &SCContentFilter) -> Result<(), MediaError> {
        // SAFETY: The block matches the completion handler signature.
        wait_for_completion(|block| unsafe {
            self.0
                .updateContentFilter_completionHandler(filter, Some(block))
        })
    }
}

/// Stream configuration shared by the control methods.
#[derive(Clone)]
struct ConfigHandle(Retained<SCStreamConfiguration>);

// SAFETY: The configuration is only read and written by capture control methods, which the
// engine serializes per session; ScreenCaptureKit copies it when applying.
unsafe impl Send for ConfigHandle {}
// SAFETY: See `Send`.
unsafe impl Sync for ConfigHandle {}

/// One-shot timer on the capture queue; cancelled when dropped.
struct QueueTimer(DispatchRetained<DispatchSource>);

impl QueueTimer {
    fn schedule(
        queue: &DispatchQueue,
        pause_ms: i64,
        leeway_ms: u64,
        handler: impl Fn() + 'static,
    ) -> QueueTimer {
        // SAFETY: The timer source type is a valid libdispatch constant and the queue is live.
        let source = unsafe {
            DispatchSource::new(
                std::ptr::addr_of!(dispatch2::_dispatch_source_type_timer).cast_mut(),
                0,
                0,
                Some(queue),
            )
        };
        let block = RcBlock::new(handler);
        // SAFETY: libdispatch copies the block; it runs on the capture queue only.
        unsafe {
            source.set_event_handler_with_block(RcBlock::as_ptr(&block));
        }
        let start = DispatchTime::NOW.time(pause_ms.max(0) * 1_000_000);
        source.set_timer(start, DispatchTime::FOREVER.0, leeway_ms * 1_000_000);
        source.resume();
        QueueTimer(source)
    }
}

impl Drop for QueueTimer {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct MainState {
    stream: Option<CaptureStream>,
    config: Option<ConfigHandle>,
    panel_pixels: (i64, i64),
    fps: i64,
    limits: Option<CaptureLimits>,
    size_limit: Option<(i64, i64)>,
    show_cursor: bool,
    display_id: u32,
}

struct QueueState {
    first_paint_pending: bool,
    intra_requested: bool,
    opening_image: Option<PixelBuffer>,
    latest_image: Option<PixelBuffer>,
    submitted_ns: i64,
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
    live_feed_id: Option<usize>,
}

struct CaptureInner {
    weak_self: Weak<CaptureInner>,
    transport: Arc<dyn MediaTransportSession>,
    queue: DispatchRetained<DispatchQueue>,
    output: Retained<CaptureOutput>,
    main: Mutex<MainState>,
    q: Mutex<QueueState>,
    trace: Mutex<Option<Arc<FrameJournal>>>,
    on_feed_stopped: Mutex<Option<Callback>>,
}

struct OutputIvars {
    capture: Weak<CaptureInner>,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - `CaptureOutput` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "MediaCaptureStreamOutput"]
    #[ivars = OutputIvars]
    struct CaptureOutput;

    unsafe impl NSObjectProtocol for CaptureOutput {}

    unsafe impl SCStreamOutput for CaptureOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output_sample_buffer(
            &self,
            stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            if let Some(capture) = self.ivars().capture.upgrade() {
                capture.on_sample(stream, sample, kind);
            }
        }
    }

    unsafe impl SCStreamDelegate for CaptureOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop_with_error(&self, stream: &SCStream, error: &NSError) {
            if let Some(capture) = self.ivars().capture.upgrade() {
                capture.on_feed_failed(stream, error);
            }
        }
    }
);

// SAFETY: The only ivar is a `Weak` to a `Send + Sync` value and NSObject is thread-safe.
unsafe impl Send for CaptureOutput {}
// SAFETY: See `Send`.
unsafe impl Sync for CaptureOutput {}

impl CaptureOutput {
    fn new(capture: Weak<CaptureInner>) -> Retained<CaptureOutput> {
        let this = CaptureOutput::alloc().set_ivars(OutputIvars { capture });
        // SAFETY: NSObject's `init` is always valid on a freshly allocated object.
        unsafe { objc2::msg_send![super(this), init] }
    }
}

/// Screen capture of one display feeding a transport session.
#[derive(Clone)]
pub struct ScreenFeed {
    inner: Arc<CaptureInner>,
}

/// Formats a value with at least one fractional digit (`12.0`, `0.5`).
fn decimal_text(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e16 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

impl ScreenFeed {
    /// Creates an idle capture that will push frames to `transport`.
    pub fn new(transport: Arc<dyn MediaTransportSession>) -> ScreenFeed {
        let attr = DispatchQueueAttr::with_qos_class(
            DispatchQueueAttr::SERIAL,
            DispatchQoS::UserInteractive,
            0,
        );
        let queue = DispatchQueue::new("media.capture", Some(&attr));
        let inner = Arc::new_cyclic(|weak: &Weak<CaptureInner>| CaptureInner {
            weak_self: weak.clone(),
            transport,
            queue,
            output: CaptureOutput::new(weak.clone()),
            main: Mutex::new(MainState {
                stream: None,
                config: None,
                panel_pixels: (2, 2),
                fps: 60,
                limits: None,
                size_limit: None,
                show_cursor: false,
                display_id: 0,
            }),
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
            trace: Mutex::new(None),
            on_feed_stopped: Mutex::new(None),
        });
        ScreenFeed { inner }
    }

    /// Sets the frame trace written from the capture callback.
    pub fn set_trace(&self, trace: Option<Arc<FrameJournal>>) {
        *lock(&self.inner.trace) = trace;
    }

    /// The frame trace, if tracing.
    pub fn trace(&self) -> Option<Arc<FrameJournal>> {
        lock(&self.inner.trace).clone()
    }

    /// Sets the callback fired (on the capture queue) when the active stream stops with an error.
    pub fn set_did_stop(&self, callback: Option<Callback>) {
        *lock(&self.inner.on_feed_stopped) = callback;
    }

    /// The prepared stream, if any.
    pub fn stream(&self) -> Option<CaptureStream> {
        lock(&self.inner.main).stream.clone()
    }

    /// Display being captured.
    pub fn display_id(&self) -> u32 {
        lock(&self.inner.main).display_id
    }

    /// The viewer reported a picture: stop keeping the first frame for idle re-pushes.
    pub fn viewer_painted(&self) {
        let inner = Arc::clone(&self.inner);
        self.inner.queue.exec_async(move || {
            let mut q = lock(&inner.q);
            q.first_paint_pending = false;
            q.opening_image = None;
        });
    }

    /// Drops buffered frames and pending re-pushes.
    pub fn stop(&self) {
        let inner = Arc::clone(&self.inner);
        self.inner.queue.exec_async(move || {
            let mut q = lock(&inner.q);
            disarm_polish_timer(&mut q);
            q.resend_timer = None;
            q.winding_down = false;
            q.was_moving = false;
            q.content_host_stamp = 0;
            q.opening_image = None;
            q.latest_image = None;
        });
    }

    /// Takes the stream out of the capture so frames from it are ignored.
    pub fn unhook_feed(&self) -> Option<CaptureStream> {
        let current = {
            let mut main = lock(&self.inner.main);
            main.config = None;
            main.stream.take()
        };
        let inner = Arc::clone(&self.inner);
        self.inner.queue.exec_sync(move || {
            lock(&inner.q).live_feed_id = None;
        });
        current
    }

    /// Resets frame state before a new stream starts; the next frame is a key frame.
    pub fn clear_frame_state(&self) {
        let inner = Arc::clone(&self.inner);
        self.inner.queue.exec_sync(move || {
            let mut q = lock(&inner.q);
            disarm_polish_timer(&mut q);
            q.resend_timer = None;
            q.winding_down = false;
            q.was_moving = false;
            q.content_host_stamp = 0;
            q.opening_image = None;
            q.latest_image = None;
            q.intra_requested = true;
        });
    }

    /// Removes this capture's output from `stream` (errors are ignored).
    pub fn drop_output(&self, stream: &CaptureStream) {
        let output = ProtocolObject::from_ref(&*self.inner.output);
        // SAFETY: Removing an output from a stream is always allowed; failure is ignored.
        let _ = unsafe {
            stream
                .0
                .removeStreamOutput_type_error(output, SCStreamOutputType::Screen)
        };
    }

    /// Re-pushes the last frame as a forced key frame.
    pub fn request_keyframe(&self) {
        let inner = Arc::clone(&self.inner);
        self.inner.queue.exec_async(move || {
            let mut q = lock(&inner.q);
            let Some(image) = q.latest_image.clone() else {
                return;
            };
            q.resend_budget = q.resend_budget.max(policy::RESEND_LIMIT);
            inner.transport.set_post_stop_settle(false);
            inner.submit_frame(&mut q, &image, monotonic_host_ns(), true);
        });
    }

    /// The encoder dropped a frame: re-push the last frame after a short delay.
    pub fn count_skip(&self) {
        let weak = Arc::downgrade(&self.inner);
        self.inner.queue.exec_async(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.note_frame_dropped_locked();
        });
    }

    /// Pushes an externally produced frame through the capture pipeline.
    pub fn accept_frame(&self, image: PixelBuffer, timestamp_ns: i64, force_key_frame: bool) {
        let inner = Arc::clone(&self.inner);
        self.inner.queue.exec_async(move || {
            let mut q = lock(&inner.q);
            inner.ingest_frame(&mut q, image, timestamp_ns, force_key_frame);
        });
    }

    /// Creates (but does not start) a stream for `display_id` at `fps`, sized for `limits` and
    /// `size_limit`. `cancel` aborts after the content query.
    pub fn prepare(
        &self,
        display_id: u32,
        fps: i64,
        limits: CaptureLimits,
        size_limit: Option<(i64, i64)>,
        show_cursor: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), MediaError> {
        let inner = &self.inner;
        lock(&inner.main).fps = fps;
        {
            let q_inner = Arc::clone(inner);
            inner.queue.exec_sync(move || {
                let mut q = lock(&q_inner.q);
                q.queue_rate = fps.max(1);
                q.motion_cadence_ms = 0;
            });
        }
        {
            let mut main = lock(&inner.main);
            main.limits = Some(limits);
            main.size_limit = size_limit;
            main.show_cursor = show_cursor;
            main.display_id = display_id;
        }
        let content = shareable_content()?;
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(MediaError::Cancelled);
        }
        let Some(display) = find_display(&content, display_id) else {
            return Err(MediaError::DisplayUnavailable);
        };
        let filter = display_filter(&display);
        let native = pixel_extent(&display, &filter, display_id);
        // SAFETY: Creating and configuring a fresh configuration object.
        let config = ConfigHandle(unsafe { SCStreamConfiguration::new() });
        {
            let mut main = lock(&inner.main);
            main.panel_pixels = native;
            adopt_fit(&main, &config);
        }
        // SAFETY: Setting documented configuration properties with constants of the right type.
        unsafe {
            config
                .0
                .setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            config.0.setColorSpaceName(kCGColorSpaceSRGB);
            config
                .0
                .setColorMatrix(kCGDisplayStreamYCbCrMatrix_ITU_R_709_2);
            config.0.setMinimumFrameInterval(shortest_interval(fps));
            config.0.setQueueDepth(6);
            config.0.setShowsCursor(show_cursor);
        }
        let delegate = ProtocolObject::from_ref(&*inner.output);
        // SAFETY: Filter, configuration and delegate are valid; the delegate outlives the stream's
        // use of it because the capture owns it.
        let stream = CaptureStream(unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config.0,
                Some(delegate),
            )
        });
        let feed_id = stream.id();
        inner.set_active_stream_id(Some(feed_id));
        let output = ProtocolObject::from_ref(&*inner.output);
        // SAFETY: The output and the capture queue are live for the stream's lifetime.
        let added = unsafe {
            stream.0.addStreamOutput_type_sampleHandlerQueue_error(
                output,
                SCStreamOutputType::Screen,
                Some(&inner.queue),
            )
        };
        if let Err(error) = added {
            inner.clear_active_stream_id_if(feed_id);
            return Err(system_error(&error));
        }
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            inner.clear_active_stream_id_if(feed_id);
            self.drop_output(&stream);
            return Err(MediaError::Cancelled);
        }
        let mut main = lock(&inner.main);
        main.config = Some(config);
        main.stream = Some(stream);
        Ok(())
    }

    /// Prepares a new stream for `display_id` with the last prepared settings.
    pub fn reprepare(&self, display_id: u32) -> Result<(), MediaError> {
        let (fps, limits, size_limit, show_cursor) = {
            let main = lock(&self.inner.main);
            let Some(limits) = main.limits else {
                return Err(MediaError::CaptureNotConfigured);
            };
            (main.fps, limits, main.size_limit, main.show_cursor)
        };
        self.prepare(display_id, fps, limits, size_limit, show_cursor, None)
    }

    /// Re-reads the display geometry and resizes the running stream.
    pub fn reload_geometry(&self) -> Result<(), MediaError> {
        let (stream, config, display_id) = {
            let main = lock(&self.inner.main);
            match (&main.stream, &main.config) {
                (Some(stream), Some(config)) if main.display_id != 0 => {
                    (stream.clone(), config.clone(), main.display_id)
                }
                _ => return Ok(()),
            }
        };
        let content = shareable_content()?;
        let Some(display) = find_display(&content, display_id) else {
            return Ok(());
        };
        let filter = display_filter(&display);
        let native = pixel_extent(&display, &filter, display_id);
        {
            let mut main = lock(&self.inner.main);
            main.panel_pixels = native;
            adopt_fit(&main, &config);
        }
        stream.swap_filter(&filter)?;
        stream.apply_config(&config)
    }

    /// Moves the running stream to another display, optionally changing rate and cursor;
    /// restores the previous settings on failure.
    pub fn switch_display(
        &self,
        next_screen_id: u32,
        fps: Option<i64>,
        show_cursor: Option<bool>,
    ) -> Result<(), MediaError> {
        let (stream, config) = {
            let main = lock(&self.inner.main);
            match (&main.stream, &main.config) {
                (Some(stream), Some(config)) => (stream.clone(), config.clone()),
                _ => return Err(MediaError::CaptureNotActive),
            }
        };
        let content = shareable_content()?;
        let Some(display) = find_display(&content, next_screen_id) else {
            return Err(MediaError::DisplayNotFound);
        };
        let filter = display_filter(&display);
        let native = pixel_extent(&display, &filter, next_screen_id);
        // SAFETY: Reading a configuration property.
        let cursor_was_shown = unsafe { config.0.showsCursor() };
        let (prev_display_id, prev_native_size, prev_fps) = {
            let mut main = lock(&self.inner.main);
            let prev = (main.display_id, main.panel_pixels, main.fps);
            main.display_id = next_screen_id;
            main.panel_pixels = native;
            if let Some(fps) = fps {
                main.fps = fps;
                // SAFETY: Setting a configuration property.
                unsafe { config.0.setMinimumFrameInterval(shortest_interval(fps)) };
            }
            if let Some(show_cursor) = show_cursor {
                main.show_cursor = show_cursor;
                // SAFETY: Setting a configuration property.
                unsafe { config.0.setShowsCursor(show_cursor) };
            }
            adopt_fit(&main, &config);
            prev
        };
        let mut reconfigured_ok = false;
        let result = (|| {
            stream.apply_config(&config)?;
            reconfigured_ok = true;
            let queue_rate = lock(&self.inner.main).fps.max(1);
            let inner = Arc::clone(&self.inner);
            self.inner.queue.exec_sync(move || {
                let mut q = lock(&inner.q);
                q.queue_rate = queue_rate;
                q.motion_cadence_ms = 0;
                disarm_polish_timer(&mut q);
                q.resend_timer = None;
                q.opening_image = None;
                q.latest_image = None;
                q.intra_requested = true;
            });
            stream.swap_filter(&filter)
        })();
        if let Err(error) = result {
            {
                let mut main = lock(&self.inner.main);
                main.display_id = prev_display_id;
                main.panel_pixels = prev_native_size;
                main.fps = prev_fps;
                main.show_cursor = cursor_was_shown;
                // SAFETY: Setting configuration properties.
                unsafe {
                    config
                        .0
                        .setMinimumFrameInterval(shortest_interval(prev_fps));
                    config.0.setShowsCursor(cursor_was_shown);
                }
                adopt_fit(&main, &config);
            }
            if reconfigured_ok {
                let _ = stream.apply_config(&config);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Changes the frame rate and/or cursor visibility of the running stream.
    pub fn update(&self, fps: Option<i64>, show_cursor: Option<bool>) -> Result<(), MediaError> {
        if let Some(fps) = fps {
            lock(&self.inner.main).fps = fps;
            let inner = Arc::clone(&self.inner);
            self.inner.queue.exec_sync(move || {
                let mut q = lock(&inner.q);
                q.queue_rate = fps.max(1);
                q.motion_cadence_ms = 0;
            });
        }
        if let Some(show_cursor) = show_cursor {
            lock(&self.inner.main).show_cursor = show_cursor;
        }
        let (stream, config) = {
            let main = lock(&self.inner.main);
            match (&main.stream, &main.config) {
                (Some(stream), Some(config)) => (stream.clone(), config.clone()),
                _ => return Ok(()),
            }
        };
        if let Some(fps) = fps {
            adopt_fit(&lock(&self.inner.main), &config);
            // SAFETY: Setting a configuration property.
            unsafe { config.0.setMinimumFrameInterval(shortest_interval(fps)) };
        }
        if let Some(show_cursor) = show_cursor {
            // SAFETY: Setting a configuration property.
            unsafe { config.0.setShowsCursor(show_cursor) };
        }
        stream.apply_config(&config)
    }
}

fn adopt_fit(main: &MainState, config: &ConfigHandle) {
    let Some(limits) = main.limits else {
        return;
    };
    let (width, height) = fit_pixels(
        main.panel_pixels.0,
        main.panel_pixels.1,
        main.fps,
        limits,
        main.size_limit,
    );
    // SAFETY: Setting configuration properties.
    unsafe {
        config.0.setWidth(width as usize);
        config.0.setHeight(height as usize);
    }
}

fn disarm_polish_timer(q: &mut QueueState) {
    q.polish_timer = None;
    q.polish_left = 0;
}

impl CaptureInner {
    fn set_active_stream_id(&self, id: Option<usize>) {
        let inner = self.weak_self.clone();
        self.queue.exec_sync(move || {
            if let Some(inner) = inner.upgrade() {
                lock(&inner.q).live_feed_id = id;
            }
        });
    }

    fn clear_active_stream_id_if(&self, id: usize) {
        let inner = self.weak_self.clone();
        self.queue.exec_sync(move || {
            if let Some(inner) = inner.upgrade() {
                let mut q = lock(&inner.q);
                if q.live_feed_id == Some(id) {
                    q.live_feed_id = None;
                }
            }
        });
    }

    fn current_cadence_ms(q: &QueueState) -> i64 {
        policy::active_frame_interval_ms(q.queue_rate, q.motion_cadence_ms)
    }

    fn wind_down_pause_ms(q: &QueueState) -> i64 {
        policy::post_stop_quiet_delay_ms(Self::current_cadence_ms(q), q.was_moving)
    }

    fn submit_frame(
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

    fn note_frame_dropped_locked(&self) {
        let mut q = lock(&self.q);
        if q.latest_image.is_none() || q.resend_budget <= 0 {
            return;
        }
        let first_pause_ms = Self::wind_down_pause_ms(&q);
        let pause_ms = if q.winding_down {
            policy::WIND_DOWN_RESEND_PAUSE_MS
        } else {
            first_pause_ms
        };
        q.resend_budget -= 1;
        q.polish_timer = None;
        q.resend_timer = None;
        let weak = self.weak_self.clone();
        let timer = QueueTimer::schedule(&self.queue, pause_ms, 2, move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let mut q = lock(&inner.q);
            let fired = q.resend_timer.take();
            let Some(image) = q.latest_image.clone() else {
                drop(q);
                drop(fired);
                return;
            };
            let instant_ns = monotonic_host_ns();
            let calm_ms = Self::wind_down_pause_ms(&q);
            let is_calm = q.winding_down
                || !q.was_moving
                || (instant_ns - q.content_host_stamp) >= calm_ms * 1_000_000;
            if is_calm {
                q.winding_down = true;
                inner.transport.set_post_stop_settle(true);
            }
            inner.submit_frame(&mut q, &image, instant_ns, false);
            inner.arm_polish_timer(&mut q);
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
        let pause_ms = policy::settle_delay_ms(step, Self::wind_down_pause_ms(q));
        let weak = self.weak_self.clone();
        let timer = QueueTimer::schedule(&self.queue, pause_ms, 5, move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let mut q = lock(&inner.q);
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
            inner.transport.set_post_stop_settle(true);
            inner.submit_frame(&mut q, &image, monotonic_host_ns(), false);
            if q.polish_left > 0 {
                inner.arm_polish_timer(&mut q);
            }
            drop(q);
            drop(fired);
        });
        q.polish_timer = Some(timer);
    }

    fn ingest_frame(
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
            disarm_polish_timer(q);
        }
        let keyframe = force_key_frame || q.intra_requested;
        q.intra_requested = false;
        self.submit_frame(q, &image, timestamp_ns, keyframe);
    }

    fn on_sample(&self, stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
        let mut q = lock(&self.q);
        if q.live_feed_id != Some(stream as *const SCStream as usize) {
            return;
        }
        // SAFETY: `sample` is a live sample buffer for the duration of the callback.
        if kind != SCStreamOutputType::Screen || !unsafe { sample.is_valid() } {
            return;
        }
        // SAFETY: As above.
        let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else {
            return;
        };
        let Some(info) = first_attachment(&attachments) else {
            return;
        };
        // SAFETY: Reading immutable ScreenCaptureKit key constants.
        let (status_key, display_key) = unsafe {
            (
                (SCStreamFrameInfoStatus as *const NSString).cast::<c_void>(),
                (SCStreamFrameInfoDisplayTime as *const NSString).cast::<c_void>(),
            )
        };
        let Some(status) = info.i64_value(status_key) else {
            return;
        };
        // SAFETY: As above.
        let stamp = unsafe {
            sample
                .presentation_time_stamp()
                .convert_scale(1_000_000_000, CMTimeRoundingMethod::Default)
        };
        let trace = lock(&self.trace).clone();
        let entered = if trace.is_some() {
            FrameJournal::host_ms()
        } else {
            0.0
        };
        let displayed = match &trace {
            Some(_) => info
                .i64_value(display_key)
                .map(|units| host_time_ms_from_system_units(units as u64))
                .unwrap_or(0.0),
            None => 0.0,
        };
        let present_ms = decimal_text(stamp.value as f64 / 1_000_000.0);
        let early_row = || {
            if let Some(trace) = &trace {
                trace.append(&format!(
                    "{present_ms},{},0,{status},{}",
                    decimal_text(entered),
                    decimal_text(displayed)
                ));
            }
        };
        let status_kind = SCFrameStatus(status as isize);
        if status_kind == SCFrameStatus::Complete || status_kind == SCFrameStatus::Started {
            // SAFETY: As above.
            let Some(image) = (unsafe { sample.image_buffer() }) else {
                early_row();
                return;
            };
            let image = PixelBuffer::new(image);
            if q.first_paint_pending {
                q.opening_image = Some(image.clone());
            }
            self.ingest_frame(&mut q, image, stamp.value, false);
        } else if status_kind == SCFrameStatus::Idle {
            let first = match &q.opening_image {
                Some(first) if stamp.value - q.submitted_ns >= 250_000_000 => first.clone(),
                _ => {
                    early_row();
                    return;
                }
            };
            let keyframe = q.intra_requested;
            q.intra_requested = false;
            self.submit_frame(&mut q, &first, stamp.value, keyframe);
        } else {
            disarm_polish_timer(&mut q);
            q.resend_timer = None;
            q.opening_image = None;
            q.latest_image = None;
            early_row();
            return;
        }
        if let Some(trace) = &trace {
            trace.append(&format!(
                "{present_ms},{},{},{status},{}",
                decimal_text(entered),
                decimal_text(FrameJournal::host_ms()),
                decimal_text(displayed)
            ));
        }
    }

    fn on_feed_failed(&self, stream: &SCStream, error: &NSError) {
        let ended_id = stream as *const SCStream as usize;
        let description = error.localizedDescription().to_string();
        let weak = self.weak_self.clone();
        self.queue.exec_async(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let callback = {
                let mut q = lock(&inner.q);
                if q.live_feed_id != Some(ended_id) {
                    return;
                }
                q.live_feed_id = None;
                disarm_polish_timer(&mut q);
                q.resend_timer = None;
                q.opening_image = None;
                q.latest_image = None;
                eprintln!("Screen capture stopped: {description}");
                lock(&inner.on_feed_stopped).clone()
            };
            if let Some(callback) = callback {
                callback();
            }
        });
    }
}

impl Drop for CaptureInner {
    fn drop(&mut self) {
        let mut q = lock(&self.q);
        q.polish_timer = None;
        q.resend_timer = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_text_format() {
        assert_eq!(decimal_text(0.0), "0.0");
        assert_eq!(decimal_text(1234.0), "1234.0");
        assert_eq!(decimal_text(16.666666), "16.666666");
    }

    #[test]
    fn frame_interval() {
        let t = shortest_interval(60);
        assert_eq!((t.value, t.timescale), (85, 6000));
        let t = shortest_interval(0);
        assert_eq!((t.value, t.timescale), (85, 100));
    }
}
