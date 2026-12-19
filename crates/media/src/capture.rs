//! ScreenCaptureKit display and window capture: stream setup and reconfiguration and frame
//! delivery on the capture queue. Re-pushes and key frame handling are in the shared frame queue.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, AnyThread, DefinedClass};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, kCGDisplayStreamYCbCrMatrix_ITU_R_709_2, CGDisplayMode,
};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeRoundingMethod};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoDisplayTime, SCStreamFrameInfoStatus, SCStreamOutput,
    SCStreamOutputType, SCWindow,
};

use crate::cf::first_attachment;
use crate::clock::host_time_ms_from_system_units;
use crate::colour::CaptureFormat;
use crate::error::MediaError;
use crate::feed::{ContentPace, FrameQueue};
use crate::ladder::{self, LadderCodec};
use crate::limits::{even_display_size, fit_pixels, CaptureLimits};
use crate::pixel::PixelBuffer;
use crate::source::CaptureSource;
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

/// Current shareable content (desktop windows included; with off-screen windows unless
/// `on_screen_only`).
fn shareable_content(on_screen_only: bool) -> Result<Retained<SCShareableContent>, MediaError> {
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
            false,
            on_screen_only,
            &block,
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

/// Looks a source up in the quick (on-screen) content first and in the full content when it is
/// not there.
fn find_quick_then_full<T, E>(
    quick: impl FnOnce() -> Option<T>,
    full: impl FnOnce() -> Result<Option<T>, E>,
) -> Result<(Option<T>, bool), E> {
    if let Some(found) = quick() {
        return Ok((Some(found), true));
    }
    full().map(|found| (found, false))
}

/// Whether a switch needs a key frame: always for a source the viewer picked; for a tab that
/// took the shared window's place only when the picture size changes (the encoder then starts
/// a new session anyway).
fn switch_needs_key_frame(follow: bool, before: (usize, usize), after: (usize, usize)) -> bool {
    !follow || before != after
}

fn find_display(content: &SCShareableContent, display_id: u32) -> Option<Retained<SCDisplay>> {
    // SAFETY: Reading the immutable display list.
    let displays = unsafe { content.displays() };
    displays
        .iter()
        // SAFETY: Reading an immutable property.
        .find(|display| unsafe { display.displayID() } == display_id)
}

fn find_window(content: &SCShareableContent, window_id: u32) -> Option<Retained<SCWindow>> {
    // SAFETY: Reading the immutable window list.
    let windows = unsafe { content.windows() };
    windows
        .iter()
        // SAFETY: Reading an immutable property.
        .find(|window| unsafe { window.windowID() } == window_id)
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

/// Pixels per point of a display, from its current mode (2 when unknown).
fn display_scale(display_id: u32) -> f64 {
    objc2_core_graphics::CGDisplayCopyDisplayMode(display_id)
        .map(|mode| {
            let points = CGDisplayMode::width(Some(&mode)) as f64;
            let pixels = CGDisplayMode::pixel_width(Some(&mode)) as f64;
            if points > 0.0 && pixels > 0.0 {
                pixels / points
            } else {
                2.0
            }
        })
        .unwrap_or(2.0)
}

/// What a stream is pointed at: its filter, its native even pixel size and, for a window, the
/// window's size in points.
struct Target {
    filter: Retained<SCContentFilter>,
    native: (i64, i64),
    window_points: Option<(f64, f64)>,
}

/// Finds `source` in `content` and builds its filter. A window is captured on its own
/// (desktop independent), at its own size in pixels.
fn resolve_target(content: &SCShareableContent, source: CaptureSource) -> Option<Target> {
    match source {
        CaptureSource::Display(display_id) => {
            let display = find_display(content, display_id)?;
            let filter = display_filter(&display);
            let native = pixel_extent(&display, &filter, display_id);
            Some(Target {
                filter,
                native,
                window_points: None,
            })
        }
        CaptureSource::Window { window, display } => {
            let window = find_window(content, window)?;
            // SAFETY: A shareable window makes a valid desktop independent filter.
            let filter = unsafe {
                SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &window)
            };
            // SAFETY: Reading an immutable property; the frame is in points.
            let frame = unsafe { window.frame() };
            let scale = if objc2::available!(macos = 14.0) {
                // SAFETY: Reading immutable filter geometry (macOS 14+).
                f64::from(unsafe { filter.pointPixelScale() })
            } else {
                display_scale(display)
            };
            let native = even_display_size(frame.size.width * scale, frame.size.height * scale);
            Some(Target {
                filter,
                native,
                window_points: Some((frame.size.width, frame.size.height)),
            })
        }
    }
}

/// Settings that differ between window and display capture. A window picture always covers the
/// whole window frame, stretched while the stream size catches up with a resize, so that
/// normalized pointer positions stay right; it has no shadow and is not clipped by the screen
/// edges. Child windows are asked for where the system offers the setting.
fn adopt_source_options(config: &ConfigHandle, source: CaptureSource) {
    let window = source.window_id().is_some();
    // SAFETY: Setting documented configuration properties, each on the version that has it.
    unsafe {
        config.0.setScalesToFit(window);
        if objc2::available!(macos = 14.0) {
            config.0.setPreservesAspectRatio(!window);
            config.0.setIgnoreShadowsSingleWindow(window);
            config.0.setIgnoreGlobalClipSingleWindow(window);
        }
        if objc2::available!(macos = 14.2) {
            config.0.setIncludeChildWindows(true);
        }
    }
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

struct MainState {
    stream: Option<CaptureStream>,
    config: Option<ConfigHandle>,
    panel_pixels: (i64, i64),
    fps: i64,
    limits: Option<CaptureLimits>,
    size_limit: Option<(i64, i64)>,
    show_cursor: bool,
    source: CaptureSource,
    window_points: Option<(f64, f64)>,
    /// Size ladder step applied to the fitted size (0 is the full fit).
    size_step: usize,
    /// CoreVideo code of the captured pictures' pixel format.
    format: u32,
}

/// What the size ladder needs to know about the capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LadderView {
    /// The full capture size: the source fitted to the codec level and the viewer's limit.
    pub full: (i64, i64),
    /// Capture frame rate.
    pub fps: i64,
    /// Negotiated codec family.
    pub codec: LadderCodec,
    /// Size ladder step in force.
    pub step: usize,
    /// Captured pictures with new content so far.
    pub pictures: u64,
    /// Host time of the latest picture with new content; 0 before the first.
    pub latest_picture_ns: i64,
}

struct CaptureInner {
    weak_self: Weak<CaptureInner>,
    frames: Arc<FrameQueue>,
    output: Retained<CaptureOutput>,
    main: Mutex<MainState>,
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

/// Screen capture of one display or window feeding a transport session.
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
        let inner = Arc::new_cyclic(|weak: &Weak<CaptureInner>| CaptureInner {
            weak_self: weak.clone(),
            frames: FrameQueue::new(transport),
            output: CaptureOutput::new(weak.clone()),
            main: Mutex::new(MainState {
                stream: None,
                config: None,
                panel_pixels: (2, 2),
                fps: 60,
                limits: None,
                size_limit: None,
                show_cursor: false,
                source: CaptureSource::Display(0),
                window_points: None,
                size_step: 0,
                format: CaptureFormat::Video420.fourcc(),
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

    /// Display being captured (the fallback display while capturing a window).
    pub fn display_id(&self) -> u32 {
        lock(&self.inner.main).source.display_id()
    }

    /// What the stream was last pointed at.
    pub fn source(&self) -> CaptureSource {
        lock(&self.inner.main).source
    }

    /// Size in points of the captured window when the stream was last pointed at it.
    pub fn window_size(&self) -> Option<(f64, f64)> {
        lock(&self.inner.main).window_points
    }

    /// The viewer reported a picture: stop keeping the first frame for idle re-pushes.
    pub fn viewer_painted(&self) {
        self.inner.frames.viewer_painted();
    }

    /// Drops buffered frames and pending re-pushes.
    pub fn stop(&self) {
        self.inner.frames.stop();
    }

    /// Takes the stream out of the capture so frames from it are ignored.
    pub fn unhook_feed(&self) -> Option<CaptureStream> {
        let current = {
            let mut main = lock(&self.inner.main);
            main.config = None;
            main.stream.take()
        };
        self.inner.frames.set_live_id(None);
        current
    }

    /// Resets frame state before a new stream starts; the next frame is a key frame.
    pub fn clear_frame_state(&self) {
        self.inner.frames.clear_frame_state();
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
        self.inner.frames.request_keyframe();
    }

    /// The encoder dropped a frame: re-push the last frame after a short delay.
    pub fn count_skip(&self) {
        self.inner.frames.count_skip();
    }

    /// Pushes an externally produced frame through the capture pipeline.
    pub fn accept_frame(&self, image: PixelBuffer, timestamp_ns: i64, force_key_frame: bool) {
        self.inner
            .frames
            .accept_frame(image, timestamp_ns, force_key_frame);
    }

    /// Sets the pixel format of streams prepared afterwards (8-bit video-range 4:2:0 until
    /// set).
    pub fn set_capture_format(&self, format: CaptureFormat) {
        self.set_pixel_format_code(format.fourcc());
    }

    /// Sets any CoreVideo pixel format code for streams prepared afterwards (the encode
    /// bench's probe asks ScreenCaptureKit for formats the host does not use).
    pub fn set_pixel_format_code(&self, code: u32) {
        lock(&self.inner.main).format = code;
    }

    /// Creates (but does not start) a stream for `source` at `fps`, sized for `limits` and
    /// `size_limit`. `cancel` aborts after the content query.
    pub fn prepare(
        &self,
        source: CaptureSource,
        fps: i64,
        limits: CaptureLimits,
        size_limit: Option<(i64, i64)>,
        show_cursor: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), MediaError> {
        let inner = &self.inner;
        lock(&inner.main).fps = fps;
        inner.frames.set_rate(fps);
        {
            let mut main = lock(&inner.main);
            main.limits = Some(limits);
            main.size_limit = size_limit;
            main.show_cursor = show_cursor;
            main.source = source;
        }
        let pixel_format = lock(&inner.main).format;
        let content = shareable_content(source.window_id().is_none())?;
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(MediaError::Cancelled);
        }
        let Some(target) = resolve_target(&content, source) else {
            return Err(match source {
                CaptureSource::Display(_) => MediaError::DisplayUnavailable,
                CaptureSource::Window { .. } => MediaError::WindowNotFound,
            });
        };
        let filter = target.filter;
        // SAFETY: Creating and configuring a fresh configuration object.
        let config = ConfigHandle(unsafe { SCStreamConfiguration::new() });
        {
            let mut main = lock(&inner.main);
            main.panel_pixels = target.native;
            main.window_points = target.window_points;
            adopt_fit(&main, &config);
        }
        adopt_source_options(&config, source);
        // SAFETY: Setting documented configuration properties with constants of the right type.
        unsafe {
            config.0.setPixelFormat(pixel_format);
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
                Some(inner.frames.queue().dispatch()),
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

    /// Prepares a new stream for `source` with the last prepared settings.
    pub fn reprepare(&self, source: CaptureSource) -> Result<(), MediaError> {
        let (fps, limits, size_limit, show_cursor) = {
            let main = lock(&self.inner.main);
            let Some(limits) = main.limits else {
                return Err(MediaError::CaptureNotConfigured);
            };
            (main.fps, limits, main.size_limit, main.show_cursor)
        };
        self.prepare(source, fps, limits, size_limit, show_cursor, None)
    }

    /// Re-reads the display or window geometry and resizes the running stream. A display or
    /// window that is gone is left to the display change and window watch to handle.
    pub fn reload_geometry(&self) -> Result<(), MediaError> {
        let (stream, config, source) = {
            let main = lock(&self.inner.main);
            match (&main.stream, &main.config) {
                (Some(stream), Some(config)) if main.source != CaptureSource::Display(0) => {
                    (stream.clone(), config.clone(), main.source)
                }
                _ => return Ok(()),
            }
        };
        let content = shareable_content(source.window_id().is_none())?;
        let Some(target) = resolve_target(&content, source) else {
            return Ok(());
        };
        {
            let mut main = lock(&self.inner.main);
            if main.source != source {
                return Ok(());
            }
            main.panel_pixels = target.native;
            main.window_points = target.window_points;
            adopt_fit(&main, &config);
        }
        stream.swap_filter(&target.filter)?;
        stream.apply_config(&config)
    }

    /// Moves the running stream to another display or window, optionally changing rate and
    /// cursor; restores the previous settings on failure.
    pub fn switch_source(
        &self,
        next: CaptureSource,
        fps: Option<i64>,
        show_cursor: Option<bool>,
    ) -> Result<(), MediaError> {
        self.switch_to(next, fps, show_cursor, None)
    }

    /// Moves the running stream to the window that took the shared window's place (a native
    /// tab), seen at host time `detected_ms`: on-screen windows are asked first, the
    /// configuration is left alone and no key frame is forced when the size stays.
    pub fn follow_window(&self, next: CaptureSource, detected_ms: f64) -> Result<(), MediaError> {
        self.switch_to(next, None, None, Some(detected_ms))
    }

    fn switch_to(
        &self,
        next: CaptureSource,
        fps: Option<i64>,
        show_cursor: Option<bool>,
        follow: Option<f64>,
    ) -> Result<(), MediaError> {
        let (stream, config) = {
            let main = lock(&self.inner.main);
            match (&main.stream, &main.config) {
                (Some(stream), Some(config)) => (stream.clone(), config.clone()),
                _ => return Err(MediaError::CaptureNotActive),
            }
        };
        let (target, quick) = find_quick_then_full(
            || {
                follow?;
                let content = shareable_content(true).ok()?;
                resolve_target(&content, next)
            },
            || shareable_content(next.window_id().is_none()).map(|c| resolve_target(&c, next)),
        )?;
        let Some(target) = target else {
            return Err(match next {
                CaptureSource::Display(_) => MediaError::DisplayNotFound,
                CaptureSource::Window { .. } => MediaError::WindowNotFound,
            });
        };
        let queried_ms = FrameJournal::host_ms();
        let filter = target.filter;
        // SAFETY: Reading configuration properties.
        let (cursor_was_shown, size_before) = unsafe {
            (
                config.0.showsCursor(),
                (config.0.width(), config.0.height()),
            )
        };
        let (prev_source, prev_window_points, prev_native_size, prev_fps) = {
            let mut main = lock(&self.inner.main);
            let prev = (main.source, main.window_points, main.panel_pixels, main.fps);
            main.source = next;
            main.window_points = target.window_points;
            main.panel_pixels = target.native;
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
        adopt_source_options(&config, next);
        // SAFETY: Reading configuration properties.
        let size_after = unsafe { (config.0.width(), config.0.height()) };
        let reconfigure = size_after != size_before
            || fps.is_some_and(|fps| fps != prev_fps)
            || show_cursor.is_some_and(|shown| shown != cursor_was_shown)
            || prev_source.window_id().is_some() != next.window_id().is_some();
        let key_frame = switch_needs_key_frame(follow.is_some(), size_before, size_after);
        let mut reconfigured_ok = false;
        let result = (|| {
            if reconfigure {
                stream.apply_config(&config)?;
            }
            reconfigured_ok = true;
            let queue_rate = lock(&self.inner.main).fps;
            self.inner.frames.reset_for_switch(queue_rate, key_frame);
            stream.swap_filter(&filter)
        })();
        if let (Some(detected_ms), Some(trace)) = (follow, self.trace()) {
            // move,detected,content found,stream updated,flags: q(uick)/f(ull) query,
            // c(onfiguration applied)/-, k(ey frame)/-, x when it failed.
            trace.append(&format!(
                "move,{},{},{},{}{}{}{}",
                decimal_text(detected_ms),
                decimal_text(queried_ms),
                decimal_text(FrameJournal::host_ms()),
                if quick { 'q' } else { 'f' },
                if reconfigure { 'c' } else { '-' },
                if key_frame { 'k' } else { '-' },
                if result.is_ok() { "" } else { "x" },
            ));
        }
        if let Err(error) = result {
            {
                let mut main = lock(&self.inner.main);
                main.source = prev_source;
                main.window_points = prev_window_points;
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
            adopt_source_options(&config, prev_source);
            if reconfigured_ok && reconfigure {
                let _ = stream.apply_config(&config);
            }
            return Err(error);
        }
        Ok(())
    }

    /// What the size ladder needs; `None` before the codec limits are known.
    pub fn ladder_view(&self) -> Option<LadderView> {
        let main = lock(&self.inner.main);
        let limits = main.limits?;
        let ContentPace {
            pictures,
            latest_ns,
        } = self.inner.frames.content_pace();
        Some(LadderView {
            full: full_fit(&main, limits),
            fps: main.fps,
            codec: LadderCodec::from_limits(limits),
            step: main.size_step,
            pictures,
            latest_picture_ns: latest_ns,
        })
    }

    /// Size ladder step in force (0 is the full fit).
    pub fn size_step(&self) -> usize {
        lock(&self.inner.main).size_step
    }

    /// Moves the stream to size ladder `step` of the fitted size, resizing the running stream
    /// in place (the encoder starts over at the new size with a key frame). Without a stream
    /// the step applies to the next one. Restores the previous step on failure.
    pub fn set_size_step(&self, step: usize) -> Result<(), MediaError> {
        self.refit_with(
            |main| std::mem::replace(&mut main.size_step, step),
            |main, previous| main.size_step = previous,
        )
    }

    /// Changes the largest capture size the viewer can show, resizing the running stream in
    /// place when the fitted size changes; the size ladder's step keeps applying on top. Without
    /// a stream the limit applies to the next one. Restores the previous limit on failure.
    pub fn set_size_limit(&self, size_limit: Option<(i64, i64)>) -> Result<(), MediaError> {
        self.refit_with(
            |main| std::mem::replace(&mut main.size_limit, size_limit),
            |main, previous| main.size_limit = previous,
        )
    }

    /// Applies `change` to the capture settings and refits the running stream; a stream whose
    /// size stays is left alone. On failure `undo` gets back what `change` returned.
    fn refit_with<T>(
        &self,
        change: impl FnOnce(&mut MainState) -> T,
        undo: impl FnOnce(&mut MainState, T),
    ) -> Result<(), MediaError> {
        let (stream, config, previous) = {
            let mut main = lock(&self.inner.main);
            let previous = change(&mut main);
            match (&main.stream, &main.config) {
                (Some(stream), Some(config)) => (stream.clone(), config.clone(), previous),
                _ => return Ok(()),
            }
        };
        // SAFETY: Reading configuration properties.
        let size_before = unsafe { (config.0.width(), config.0.height()) };
        adopt_fit(&lock(&self.inner.main), &config);
        // SAFETY: Reading configuration properties.
        let size_after = unsafe { (config.0.width(), config.0.height()) };
        if size_after == size_before {
            return Ok(());
        }
        let result = stream.apply_config(&config);
        if result.is_err() {
            let mut main = lock(&self.inner.main);
            undo(&mut main, previous);
            adopt_fit(&main, &config);
        }
        result
    }

    /// Changes the frame rate and/or cursor visibility of the running stream.
    pub fn update(&self, fps: Option<i64>, show_cursor: Option<bool>) -> Result<(), MediaError> {
        if let Some(fps) = fps {
            lock(&self.inner.main).fps = fps;
            self.inner.frames.set_rate(fps);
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

/// The source's size fitted to the codec level at the capture rate and the viewer's limit.
fn full_fit(main: &MainState, limits: CaptureLimits) -> (i64, i64) {
    fit_pixels(
        main.panel_pixels.0,
        main.panel_pixels.1,
        main.fps,
        limits,
        main.size_limit,
    )
}

/// Sets the stream size: the full fit at the size ladder's step.
fn adopt_fit(main: &MainState, config: &ConfigHandle) {
    let Some(limits) = main.limits else {
        return;
    };
    let (width, height) = ladder::scaled_size(full_fit(main, limits), main.size_step);
    // SAFETY: Setting configuration properties.
    unsafe {
        config.0.setWidth(width as usize);
        config.0.setHeight(height as usize);
    }
}

impl CaptureInner {
    fn set_active_stream_id(&self, id: Option<usize>) {
        self.frames.set_live_id(id);
    }

    fn clear_active_stream_id_if(&self, id: usize) {
        self.frames.clear_live_id_if(id);
    }

    fn on_sample(&self, stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
        let mut q = self.frames.state();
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
            if q.is_stale(stamp.value) {
                // Captured before the switch: from the source left behind.
                early_row();
                return;
            }
            let image = PixelBuffer::new(image);
            if q.first_paint_pending {
                q.opening_image = Some(image.clone());
            }
            if q.first_after_switch {
                if let Some(trace) = &trace {
                    // The first picture of a new source: moveFrame,pts,callback,-,display.
                    trace.append(&format!(
                        "moveFrame,{present_ms},{},-,{}",
                        decimal_text(entered),
                        decimal_text(displayed)
                    ));
                }
            }
            self.frames.ingest_frame(&mut q, image, stamp.value, false);
        } else if status_kind == SCFrameStatus::Idle {
            if !self.frames.repush_opening(&mut q, stamp.value) {
                early_row();
                return;
            }
        } else {
            q.forget_pictures();
            if status_kind == SCFrameStatus::Stopped {
                q.note_lost();
            }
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
        self.frames.queue().exec_async(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let callback = {
                let mut q = inner.frames.state();
                if !inner.frames.feed_failed(&mut q, ended_id) {
                    return;
                }
                eprintln!("Screen capture stopped: {description}");
                lock(&inner.on_feed_stopped).clone()
            };
            if let Some(callback) = callback {
                callback();
            }
        });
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
    fn a_tab_of_the_same_size_needs_no_key_frame() {
        assert!(!switch_needs_key_frame(true, (840, 1758), (840, 1758)));
        assert!(switch_needs_key_frame(true, (840, 1758), (840, 1702)));
        // A source the viewer picked always starts with one.
        assert!(switch_needs_key_frame(false, (840, 1758), (840, 1758)));
    }

    #[test]
    fn the_quick_query_falls_back_to_the_full_one() {
        let full_asked = std::cell::Cell::new(false);
        let full = || {
            full_asked.set(true);
            Ok::<_, ()>(Some("off-screen"))
        };
        assert_eq!(
            find_quick_then_full(|| Some("on screen"), full),
            Ok((Some("on screen"), true))
        );
        assert!(!full_asked.get(), "found on screen: no full query");
        assert_eq!(
            find_quick_then_full(|| None, full),
            Ok((Some("off-screen"), false))
        );
        assert!(full_asked.get());
        assert_eq!(
            find_quick_then_full(|| None::<&str>, || Ok::<_, ()>(None)),
            Ok((None, false))
        );
        assert_eq!(find_quick_then_full(|| None::<&str>, || Err(())), Err(()));
    }

    #[test]
    fn frame_interval() {
        let t = shortest_interval(60);
        assert_eq!((t.value, t.timescale), (85, 6000));
        let t = shortest_interval(0);
        assert_eq!((t.value, t.timescale), (85, 100));
    }
}
