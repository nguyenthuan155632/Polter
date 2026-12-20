//! Display capture on Linux and Windows with the same interface as the macOS capture. A backend
//! (X11, wlroots screencopy, the desktop portal; on Windows the capture of `polter-win-media`)
//! delivers whole-output pictures; this layer sizes them for the negotiated limits, keeps only
//! the newest picture when the pipeline is behind, and hands them to the shared frame queue.
//! Linux scales the BGRX picture here; a Windows picture is usually a Direct3D texture, which
//! only takes the new size and is scaled by the encoder's video processor.
//!
//! On X11 one window can be captured instead of an output: its own area at its own size, which
//! follows the window's resizes. Wayland sessions and Windows refuse windows.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use polter_desktop::{Desktop, Output};

#[cfg(target_os = "linux")]
use super::convert::{scale, BufferPool};
use super::source::{
    start_source, start_window_source, CaptureSource, SourceEvents, SourceOptions,
};
use crate::clock::monotonic_host_ns;
use crate::cursor::note_shape;
use crate::error::MediaError;
use crate::feed::{ContentPace, FrameQueue, OPENING_REPUSH_NS};
use crate::ladder::{self, LadderCodec};
use crate::limits::{fit_pixels, CaptureLimits};
use crate::pixel::PixelBuffer;
use crate::policy::CursorReport;
use crate::queue::QueueTimer;
use crate::source::CaptureSource as Target;
use crate::trace::FrameJournal;
use crate::transport::{Callback, MediaTransportSession};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static NEXT_STREAM_ID: AtomicUsize = AtomicUsize::new(1);

/// What a stream reads.
#[derive(Debug, Clone)]
enum StreamArea {
    /// A whole output.
    Display(Output),
    /// One window (an X11 client window id).
    Window(u32),
}

struct StreamCore {
    id: usize,
    desktop: Desktop,
    area: StreamArea,
    options: Mutex<SourceOptions>,
    source: Mutex<Option<Box<dyn CaptureSource>>>,
    events: Arc<dyn SourceEvents>,
}

/// A prepared capture of one output; frames flow between `begin_feed` and `end_feed`.
#[derive(Clone)]
pub struct CaptureStream(Arc<StreamCore>);

impl CaptureStream {
    /// Starts capturing.
    pub fn begin_feed(&self) -> Result<(), MediaError> {
        let mut source = lock(&self.0.source);
        if source.is_some() {
            return Ok(());
        }
        let options = *lock(&self.0.options);
        let events = Arc::clone(&self.0.events);
        *source = Some(match &self.0.area {
            StreamArea::Display(output) => start_source(&self.0.desktop, output, options, events)?,
            StreamArea::Window(window) => {
                start_window_source(&self.0.desktop, *window, options, events)?
            }
        });
        Ok(())
    }

    /// Stops capturing and waits for the backend to finish.
    pub fn end_feed(&self) -> Result<(), MediaError> {
        let taken = lock(&self.0.source).take();
        if let Some(mut source) = taken {
            source.stop();
        }
        Ok(())
    }

    fn set_fps(&self, fps: i64) {
        lock(&self.0.options).fps = fps;
        if let Some(source) = lock(&self.0.source).as_ref() {
            source.set_fps(fps);
        }
    }

    fn set_show_cursor(&self, show: bool) {
        lock(&self.0.options).show_cursor = show;
        if let Some(source) = lock(&self.0.source).as_ref() {
            source.set_show_cursor(show);
        }
    }

    fn is_running(&self) -> bool {
        lock(&self.0.source).is_some()
    }
}

struct MainState {
    stream: Option<CaptureStream>,
    panel_pixels: (i64, i64),
    fps: i64,
    limits: Option<CaptureLimits>,
    size_limit: Option<(i64, i64)>,
    /// A size limit the viewer asked for since, taken by the next prepared stream.
    next_size_limit: Option<Option<(i64, i64)>>,
    show_cursor: bool,
    source: Target,
    /// Pixel size of the captured window when the stream was last pointed at it.
    window_pixels: Option<(i64, i64)>,
    /// Size ladder step applied to the fitted size (0 is the full fit).
    size_step: usize,
}

/// What the size ladder reads from the capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    main: Mutex<MainState>,
    pending: Mutex<Option<(PixelBuffer, i64)>>,
    /// The latest backend picture before scaling, with its stream, kept while a ladder step
    /// shrinks the picture: a still screen sends no new one, so a step change sends this again.
    unscaled: Mutex<Option<(usize, PixelBuffer)>>,
    #[cfg(target_os = "linux")]
    scaler: Mutex<BufferPool>,
    opening_timer: Mutex<Option<QueueTimer>>,
    cursor: Mutex<CursorReport>,
    trace: Mutex<Option<Arc<FrameJournal>>>,
    on_feed_stopped: Mutex<Option<Callback>>,
    /// The latest picture was in GPU memory (DMA-BUF).
    gpu_memory: AtomicBool,
}

/// Screen capture of one display feeding a transport session.
#[derive(Clone)]
pub struct ScreenFeed {
    inner: Arc<CaptureInner>,
}

/// Forwards backend events of one stream to the capture, ignoring stale streams.
struct StreamEvents {
    capture: Weak<CaptureInner>,
    id: usize,
    failed: AtomicBool,
}

impl SourceEvents for StreamEvents {
    fn frame(&self, image: PixelBuffer, timestamp_ns: i64) {
        if let Some(inner) = self.capture.upgrade() {
            inner.deliver(self.id, image, timestamp_ns);
        }
    }

    fn cursor(&self, report: CursorReport) {
        if let Some(inner) = self.capture.upgrade() {
            if let CursorReport::Shape(shape) = report {
                note_shape(shape);
            }
            *lock(&inner.cursor) = report;
        }
    }

    fn resized(&self, width: usize, height: usize) {
        if let Some(inner) = self.capture.upgrade() {
            let mut main = lock(&inner.main);
            if main.stream.as_ref().is_some_and(|s| s.0.id == self.id) {
                main.panel_pixels = (width as i64, height as i64);
            }
        }
    }

    fn failed(&self, error: MediaError) {
        if self.failed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(inner) = self.capture.upgrade() {
            inner.on_feed_failed(self.id, error);
        }
    }
}

impl ScreenFeed {
    /// Creates an idle capture that will push frames to `transport`.
    pub fn new(transport: Arc<dyn MediaTransportSession>) -> ScreenFeed {
        let inner = Arc::new_cyclic(|weak: &Weak<CaptureInner>| CaptureInner {
            weak_self: weak.clone(),
            frames: FrameQueue::new(transport),
            main: Mutex::new(MainState {
                stream: None,
                panel_pixels: (2, 2),
                fps: 60,
                limits: None,
                size_limit: None,
                next_size_limit: None,
                show_cursor: false,
                source: Target::Display(0),
                window_pixels: None,
                size_step: 0,
            }),
            pending: Mutex::new(None),
            unscaled: Mutex::new(None),
            #[cfg(target_os = "linux")]
            scaler: Mutex::new(BufferPool::default()),
            opening_timer: Mutex::new(None),
            cursor: Mutex::new(CursorReport::Shape("default")),
            trace: Mutex::new(None),
            on_feed_stopped: Mutex::new(None),
            gpu_memory: AtomicBool::new(false),
        });
        ScreenFeed { inner }
    }

    /// Sets the frame trace written for each delivered picture.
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
    pub fn source(&self) -> Target {
        lock(&self.inner.main).source
    }

    /// Size in points of the captured window when the stream was last pointed at it (on X11 a
    /// point is a pixel).
    pub fn window_size(&self) -> Option<(f64, f64)> {
        lock(&self.inner.main)
            .window_pixels
            .map(|(w, h)| (w as f64, h as f64))
    }

    /// What the viewer should do about the cursor, as the running backend last reported.
    pub fn cursor_report(&self) -> CursorReport {
        lock(&self.inner.cursor).clone()
    }

    /// Where the latest picture was: `"dmabuf"` (GPU memory, handed to the encoder without a
    /// copy) or `"shm"` (memory).
    pub fn capture_memory(&self) -> &'static str {
        if self.inner.gpu_memory.load(Ordering::Relaxed) {
            "dmabuf"
        } else {
            "shm"
        }
    }

    /// The viewer reported a picture: stop keeping the first frame for idle re-pushes.
    pub fn viewer_painted(&self) {
        self.inner.frames.viewer_painted();
    }

    /// Drops buffered frames and pending re-pushes.
    pub fn stop(&self) {
        lock(&self.inner.unscaled).take();
        lock(&self.inner.pending).take();
        lock(&self.inner.opening_timer).take();
        self.inner.frames.stop();
    }

    /// Takes the stream out of the capture so frames from it are ignored.
    pub fn unhook_feed(&self) -> Option<CaptureStream> {
        let current = lock(&self.inner.main).stream.take();
        self.inner.frames.set_live_id(None);
        lock(&self.inner.unscaled).take();
        current
    }

    /// Resets frame state before a new stream starts; the next frame is a key frame.
    pub fn clear_frame_state(&self) {
        lock(&self.inner.unscaled).take();
        lock(&self.inner.pending).take();
        self.inner.frames.clear_frame_state();
    }

    /// Stops `stream` if it still runs (errors are ignored).
    pub fn drop_output(&self, stream: &CaptureStream) {
        let _ = stream.end_feed();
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

    /// Creates (but does not start) a stream for `target` at `fps`, sized for `limits` and
    /// `size_limit`. `cancel` aborts after the lookup. Windows are captured on X11 only.
    pub fn prepare(
        &self,
        target: Target,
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
            main.next_size_limit = None;
            main.show_cursor = show_cursor;
            main.source = target;
        }
        let found = resolve(target)?;
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(MediaError::Cancelled);
        }
        let stream = inner.make_stream(found.desktop, found.area, fps, show_cursor);
        inner.frames.set_live_id(Some(stream.0.id));
        let mut main = lock(&inner.main);
        main.panel_pixels = found.pixels;
        main.window_pixels = found.window_pixels;
        main.stream = Some(stream);
        Ok(())
    }

    /// Prepares a new stream for `target` with the last prepared settings.
    pub fn reprepare(&self, target: Target) -> Result<(), MediaError> {
        let (fps, limits, size_limit, show_cursor) = {
            let main = lock(&self.inner.main);
            let Some(limits) = main.limits else {
                return Err(MediaError::CaptureNotConfigured);
            };
            let size_limit = main.next_size_limit.unwrap_or(main.size_limit);
            (main.fps, limits, size_limit, main.show_cursor)
        };
        self.prepare(target, fps, limits, size_limit, show_cursor, None)
    }

    /// Records the largest capture size the viewer can show. On Linux the running stream
    /// takes it at once: pictures are scaled to it from now on, and the latest picture is sent
    /// again at the new size, since a still screen sends no new one. On Windows the running
    /// stream keeps its size; the limit applies from the next prepared stream.
    pub fn set_size_limit(&self, size_limit: Option<(i64, i64)>) -> Result<(), MediaError> {
        if cfg!(target_os = "linux") {
            let previous = {
                let mut main = lock(&self.inner.main);
                main.next_size_limit = None;
                std::mem::replace(&mut main.size_limit, size_limit)
            };
            if previous != size_limit {
                let step = self.size_step();
                self.inner.deliver_again((previous, step));
            }
        } else {
            lock(&self.inner.main).next_size_limit = Some(size_limit);
        }
        Ok(())
    }

    /// Re-reads the size of the captured window. The backends follow size changes of their
    /// output or window themselves; this only refreshes [`Self::window_size`]. A window that is
    /// gone is left to the window watch.
    pub fn reload_geometry(&self) -> Result<(), MediaError> {
        let source = lock(&self.inner.main).source;
        if source.window_id().is_none() {
            return Ok(());
        }
        let found = match resolve(source) {
            Ok(found) => found,
            Err(MediaError::WindowNotFound) => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut main = lock(&self.inner.main);
        if main.source == source {
            main.panel_pixels = found.pixels;
            main.window_pixels = found.window_pixels;
        }
        Ok(())
    }

    /// Moves the running stream to another display or window, optionally changing rate and
    /// cursor; keeps the previous stream when the new one cannot start.
    pub fn switch_source(
        &self,
        next: Target,
        fps: Option<i64>,
        show_cursor: Option<bool>,
    ) -> Result<(), MediaError> {
        self.switch_to(next, fps, show_cursor, None)
    }

    /// Moves the running stream to the window that took the shared window's place, seen at
    /// host time `detected_ms`: the new window's stream starts before the old one stops, and
    /// no key frame is forced when the picture size stays.
    pub fn follow_window(&self, next: Target, detected_ms: f64) -> Result<(), MediaError> {
        self.switch_to(next, None, None, Some(detected_ms))
    }

    fn switch_to(
        &self,
        next: Target,
        fps: Option<i64>,
        show_cursor: Option<bool>,
        follow: Option<f64>,
    ) -> Result<(), MediaError> {
        let (old, cur_fps, cur_cursor) = {
            let main = lock(&self.inner.main);
            match &main.stream {
                Some(stream) => (stream.clone(), main.fps, main.show_cursor),
                None => return Err(MediaError::CaptureNotActive),
            }
        };
        let found = resolve(next).map_err(|e| match e {
            MediaError::DisplayUnavailable => MediaError::DisplayNotFound,
            other => other,
        })?;
        let queried_ms = FrameJournal::host_ms();
        let fps = fps.unwrap_or(cur_fps);
        let show_cursor = show_cursor.unwrap_or(cur_cursor);
        let fresh = self
            .inner
            .make_stream(found.desktop, found.area, fps, show_cursor);
        // The new stream is the live one before it starts, so its first picture is kept: a
        // window that does not change sends no second one.
        let (previous, key_frame) = {
            let mut main = lock(&self.inner.main);
            let fit = |pixels: (i64, i64)| match main.limits {
                Some(limits) => ladder::scaled_size(
                    fit_pixels(pixels.0, pixels.1, fps, limits, main.size_limit),
                    main.size_step,
                ),
                None => pixels,
            };
            let key_frame =
                switch_needs_key_frame(follow.is_some(), fit(main.panel_pixels), fit(found.pixels));
            let previous = (
                main.source,
                main.fps,
                main.show_cursor,
                main.panel_pixels,
                main.window_pixels,
            );
            main.source = next;
            main.fps = fps;
            main.show_cursor = show_cursor;
            main.panel_pixels = found.pixels;
            main.window_pixels = found.window_pixels;
            main.stream = Some(fresh.clone());
            (previous, key_frame)
        };
        self.inner.frames.set_live_id(Some(fresh.0.id));
        self.inner.frames.reset_for_switch(fps, key_frame);
        lock(&self.inner.pending).take();
        let started = if old.is_running() {
            fresh.begin_feed()
        } else {
            Ok(())
        };
        if let (Some(detected_ms), Some(trace)) = (follow, self.trace()) {
            // move,detected,window found,stream started,flags: k(ey frame)/-, x when it failed.
            trace.append(&format!(
                "move,{detected_ms:.3},{queried_ms:.3},{:.3},{}{}",
                FrameJournal::host_ms(),
                if key_frame { 'k' } else { '-' },
                if started.is_ok() { "" } else { "x" },
            ));
        }
        if let Err(error) = started {
            let (source, fps, show_cursor, panel_pixels, window_pixels) = previous;
            {
                let mut main = lock(&self.inner.main);
                main.source = source;
                main.fps = fps;
                main.show_cursor = show_cursor;
                main.panel_pixels = panel_pixels;
                main.window_pixels = window_pixels;
                main.stream = Some(old.clone());
            }
            self.inner.frames.set_live_id(Some(old.0.id));
            self.inner.frames.reset_for_switch(fps, true);
            return Err(error);
        }
        let _ = old.end_feed();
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

    /// Moves the stream to size ladder `step` of the fitted size. Pictures are scaled to it
    /// from now on (the encoder starts over at the new size with a key frame); the latest
    /// picture is sent again at the new size, since a still screen sends no new one. Without a
    /// stream the step applies to the next one.
    pub fn set_size_step(&self, step: usize) -> Result<(), MediaError> {
        let (previous, size_limit) = {
            let mut main = lock(&self.inner.main);
            (
                std::mem::replace(&mut main.size_step, step),
                main.size_limit,
            )
        };
        if previous != step {
            self.inner.deliver_again((size_limit, previous));
        }
        Ok(())
    }

    /// Changes the frame rate and/or cursor drawing of the running stream.
    pub fn update(&self, fps: Option<i64>, show_cursor: Option<bool>) -> Result<(), MediaError> {
        let stream = {
            let mut main = lock(&self.inner.main);
            if let Some(fps) = fps {
                main.fps = fps;
            }
            if let Some(show) = show_cursor {
                main.show_cursor = show;
            }
            main.stream.clone()
        };
        if let Some(fps) = fps {
            self.inner.frames.set_rate(fps);
        }
        if let Some(stream) = stream {
            if let Some(fps) = fps {
                stream.set_fps(fps);
            }
            if let Some(show) = show_cursor {
                stream.set_show_cursor(show);
            }
        }
        Ok(())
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

/// Whether a switch needs a key frame: always for a source the viewer picked; for a window that
/// took the shared window's place only when the picture size changes.
fn switch_needs_key_frame(follow: bool, before: (i64, i64), after: (i64, i64)) -> bool {
    !follow || before != after
}

/// A source looked up: where to read it and how large it is.
struct Found {
    desktop: Desktop,
    area: StreamArea,
    pixels: (i64, i64),
    window_pixels: Option<(i64, i64)>,
}

/// Looks `target` up: [`MediaError::DisplayUnavailable`] for a missing display,
/// [`MediaError::WindowNotFound`] for a missing window and for any window outside X11 and
/// wlroots.
fn resolve(target: Target) -> Result<Found, MediaError> {
    match target {
        Target::Display(display_id) => {
            let (desktop, output) = find_output(display_id)?;
            let pixels = (
                i64::from(output.pixel_width),
                i64::from(output.pixel_height),
            );
            Ok(Found {
                desktop,
                area: StreamArea::Display(output),
                pixels,
                window_pixels: None,
            })
        }
        Target::Window { window, .. } => {
            let (desktop, width, height) = find_window(window)?;
            let pixels = (i64::from(width), i64::from(height));
            Ok(Found {
                desktop,
                area: StreamArea::Window(window),
                pixels,
                window_pixels: Some(pixels),
            })
        }
    }
}

/// The detected desktop and the output with `display_id`.
fn find_output(display_id: u32) -> Result<(Desktop, Output), MediaError> {
    let desktop = polter_desktop::detect();
    if let Desktop::Unsupported(why) = &desktop {
        return Err(MediaError::Message(why.clone()));
    }
    let outputs = polter_desktop::outputs_of(&desktop).map_err(MediaError::Message)?;
    let output = outputs
        .into_iter()
        .find(|o| o.id == display_id)
        .ok_or(MediaError::DisplayUnavailable)?;
    Ok((desktop, output))
}

/// The desktop and the pixel size of window `window`: an X11 client window, a wlroots
/// toplevel, or a window picked at the computer on GNOME and KDE.
#[cfg(target_os = "linux")]
fn find_window(window: u32) -> Result<(Desktop, u32, u32), MediaError> {
    let desktop = polter_desktop::detect();
    let size = match desktop {
        Desktop::X11 => super::x11::window_size(None, window)?,
        Desktop::Wlroots => super::ext_capture::window_size(window)?,
        Desktop::Portal => super::portal::window_size(window),
        _ => None,
    };
    let (width, height) = size.ok_or(MediaError::WindowNotFound)?;
    Ok((desktop, width, height))
}

/// Windows are not captured on Windows.
#[cfg(not(target_os = "linux"))]
fn find_window(_window: u32) -> Result<(Desktop, u32, u32), MediaError> {
    Err(MediaError::WindowNotFound)
}

impl CaptureInner {
    fn make_stream(
        &self,
        desktop: Desktop,
        area: StreamArea,
        fps: i64,
        show_cursor: bool,
    ) -> CaptureStream {
        let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
        CaptureStream(Arc::new(StreamCore {
            id,
            desktop,
            area,
            options: Mutex::new(SourceOptions { fps, show_cursor }),
            source: Mutex::new(None),
            events: Arc::new(StreamEvents {
                capture: self.weak_self.clone(),
                id,
                failed: AtomicBool::new(false),
            }),
        }))
    }

    /// Takes a backend picture: scales it to the negotiated size at the size ladder's step and
    /// leaves it for the capture queue. A picture still waiting there is replaced, so a slow encoder or transport skips
    /// pictures instead of falling behind.
    fn deliver(&self, stream_id: usize, image: PixelBuffer, timestamp_ns: i64) {
        let mut unscaled = lock(&self.unscaled);
        self.deliver_from(&mut unscaled, stream_id, image, timestamp_ns);
    }

    /// Sends the latest picture again when the viewer's size limit or the size ladder's step
    /// changed from `previous` (limit, step) and that changes its size. On Windows only a
    /// picture a step shrank is kept for this; on Linux the latest picture always is.
    fn deliver_again(&self, previous: (Option<(i64, i64)>, usize)) {
        let mut unscaled = lock(&self.unscaled);
        let Some((stream_id, image)) = unscaled.clone() else {
            return;
        };
        let resized = {
            let main = lock(&self.main);
            main.limits.is_some_and(|limits| {
                let fit = |size_limit| {
                    fit_pixels(
                        image.width() as i64,
                        image.height() as i64,
                        main.fps,
                        limits,
                        size_limit,
                    )
                };
                ladder::scaled_size(fit(previous.0), previous.1)
                    != ladder::scaled_size(fit(main.size_limit), main.size_step)
            })
        };
        if resized {
            self.deliver_from(&mut unscaled, stream_id, image, monotonic_host_ns());
        }
    }

    /// [`Self::deliver`] with the kept unscaled picture locked, so a picture sent again never
    /// overtakes a newer one.
    fn deliver_from(
        &self,
        unscaled: &mut Option<(usize, PixelBuffer)>,
        stream_id: usize,
        image: PixelBuffer,
        timestamp_ns: i64,
    ) {
        let (target, step) = {
            let main = lock(&self.main);
            if main.stream.as_ref().is_none_or(|s| s.0.id != stream_id) {
                *unscaled = None;
                return;
            }
            let target = main.limits.map(|limits| {
                ladder::scaled_size(
                    fit_pixels(
                        image.width() as i64,
                        image.height() as i64,
                        main.fps,
                        limits,
                        main.size_limit,
                    ),
                    main.size_step,
                )
            });
            (target, main.size_step)
        };
        #[cfg(target_os = "linux")]
        self.gpu_memory
            .store(image.dmabuf().is_some(), Ordering::Relaxed);
        let keep = target.is_some() && (cfg!(target_os = "linux") || step > 0);
        *unscaled = keep.then(|| (stream_id, image.clone()));
        let image = match target {
            Some((w, h)) if (w as usize, h as usize) != (image.width(), image.height()) => {
                self.resize(&image, w.max(1) as usize, h.max(1) as usize)
            }
            _ => image,
        };
        let replaced = lock(&self.pending).replace((image, timestamp_ns)).is_some();
        if replaced {
            return;
        }
        let weak = self.weak_self.clone();
        self.frames.queue().exec_async(move || {
            if let Some(inner) = weak.upgrade() {
                inner.ingest_pending(stream_id);
            }
        });
    }

    /// The picture at the negotiated size: scaled in memory on Linux; a picture in GPU memory
    /// (DMA-BUF) only takes the size, which the encoder's video processor scales it to.
    #[cfg(target_os = "linux")]
    fn resize(&self, image: &PixelBuffer, width: usize, height: usize) -> PixelBuffer {
        if image.dmabuf().is_some() {
            return image.sized(width, height);
        }
        scale(image, width, height, &mut lock(&self.scaler))
    }

    /// The picture at the negotiated size: on Windows the same pixels with the size the
    /// encoder scales them to on the GPU.
    #[cfg(target_os = "windows")]
    fn resize(&self, image: &PixelBuffer, width: usize, height: usize) -> PixelBuffer {
        image.sized(width, height)
    }

    fn ingest_pending(&self, stream_id: usize) {
        let Some((image, timestamp_ns)) = lock(&self.pending).take() else {
            return;
        };
        let entered = FrameJournal::host_ms();
        let mut q = self.frames.state();
        if q.live_feed_id != Some(stream_id) {
            return;
        }
        let opening = q.first_paint_pending;
        if opening {
            q.opening_image = Some(image.clone());
        }
        self.frames.ingest_frame(&mut q, image, timestamp_ns, false);
        drop(q);
        if opening {
            self.arm_opening_timer(stream_id);
        }
        if let Some(trace) = lock(&self.trace).clone() {
            trace.append(&format!(
                "{:.3},{entered:.3},{:.3},0,0.0",
                timestamp_ns as f64 / 1_000_000.0,
                FrameJournal::host_ms()
            ));
        }
    }

    /// While the viewer has not painted, re-sends the first picture when the screen stays
    /// idle, as the macOS capture does on its idle frames.
    fn arm_opening_timer(&self, stream_id: usize) {
        let weak = self.weak_self.clone();
        let pause_ms = OPENING_REPUSH_NS / 1_000_000;
        let timer = self.frames.queue().after(pause_ms, 10, move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let again = {
                let mut q = inner.frames.state();
                if q.live_feed_id != Some(stream_id) || q.opening_image.is_none() {
                    false
                } else {
                    inner.frames.repush_opening(&mut q, monotonic_host_ns());
                    true
                }
            };
            if again {
                inner.arm_opening_timer(stream_id);
            } else {
                let fired = lock(&inner.opening_timer).take();
                drop(fired);
            }
        });
        let previous = lock(&self.opening_timer).replace(timer);
        drop(previous);
    }

    fn on_feed_failed(&self, stream_id: usize, error: MediaError) {
        let weak = self.weak_self.clone();
        self.frames.queue().exec_async(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let callback = {
                let mut q = inner.frames.state();
                if !inner.frames.feed_failed(&mut q, stream_id) {
                    return;
                }
                if error == MediaError::WindowNotFound {
                    // The shared window closed: the usual end of sharing it, not a failure.
                    eprintln!("The shared window was closed");
                } else {
                    eprintln!("Screen capture stopped: {error}");
                }
                lock(&inner.on_feed_stopped).clone()
            };
            lock(&inner.opening_timer).take();
            if let Some(callback) = callback {
                callback();
            }
        });
    }
}

impl Drop for CaptureInner {
    fn drop(&mut self) {
        if let Some(stream) = lock(&self.main).stream.take() {
            let _ = stream.end_feed();
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::transport::{
        DataCallback, LabelCallback, MediaTransportAnswerResult, MediaTransportOfferOptions,
        MediaTransportSessionSnapshot, StatsMap,
    };

    /// A transport that only keeps the size of each picture pushed to it.
    #[derive(Default)]
    struct SizeLog(Mutex<Vec<(usize, usize)>>);

    impl MediaTransportSession for SizeLog {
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
        fn push_video_frame(&self, buffer: &PixelBuffer, _timestamp_ns: i64, _key: bool) {
            lock(&self.0).push((buffer.width(), buffer.height()));
        }
        fn push_audio_pcm(&self, _interleaved_i16: &[i16], _host_time: u64) {}
    }

    impl SizeLog {
        /// Waits until a picture of `size` was pushed after the first `seen` ones.
        fn wait_for(&self, seen: usize, size: (usize, usize)) -> bool {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if lock(&self.0).iter().skip(seen).any(|s| *s == size) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        }

        fn count(&self) -> usize {
            lock(&self.0).len()
        }
    }

    /// Limits that never shrink the test pictures.
    const LIMITS: CaptureLimits = CaptureLimits {
        block_edge: 16,
        frame_budget: 1 << 20,
        rate_budget: 1 << 30,
    };

    /// A capture of a `size` source with a live (not started) stream, and what it pushed.
    fn feed_of(size: (i64, i64), size_limit: Option<(i64, i64)>) -> (ScreenFeed, Arc<SizeLog>) {
        let log = Arc::new(SizeLog::default());
        let feed = ScreenFeed::new(log.clone());
        let stream = feed
            .inner
            .make_stream(Desktop::X11, StreamArea::Window(1), 60, false);
        feed.inner.frames.set_live_id(Some(stream.0.id));
        let mut main = lock(&feed.inner.main);
        main.limits = Some(LIMITS);
        main.size_limit = size_limit;
        main.panel_pixels = size;
        main.stream = Some(stream);
        drop(main);
        (feed, log)
    }

    /// Hands `feed` a backend picture of `size` from its live stream.
    fn picture(feed: &ScreenFeed, size: (usize, usize)) {
        let id = feed.stream().unwrap().0.id;
        let bytes = Arc::new(vec![0x40; size.0 * size.1 * 4]);
        let image = PixelBuffer::from_bgrx(size.0, size.1, size.0 * 4, bytes);
        feed.inner.deliver(id, image, monotonic_host_ns());
    }

    #[test]
    fn a_step_shrinks_the_pictures_and_the_full_size_comes_back_on_a_still_screen() {
        let (feed, log) = feed_of((1920, 1080), None);
        picture(&feed, (1920, 1080));
        assert!(log.wait_for(0, (1920, 1080)));

        feed.set_size_step(1).unwrap();
        assert_eq!(feed.size_step(), 1);
        picture(&feed, (1920, 1080));
        assert!(log.wait_for(0, (1440, 810)));

        // A deeper step resends the latest picture smaller.
        let seen = log.count();
        feed.set_size_step(3).unwrap();
        assert!(log.wait_for(seen, (960, 540)));

        // The screen stays still: the latest picture comes back at the full size.
        let seen = log.count();
        feed.set_size_step(0).unwrap();
        assert!(log.wait_for(seen, (1920, 1080)));

        let view = feed.ladder_view().unwrap();
        assert_eq!(view.full, (1920, 1080));
        assert_eq!(view.step, 0);
        assert_eq!(view.fps, 60);
        assert!(view.pictures >= 4);
        assert!(view.latest_picture_ns > 0);
    }

    #[test]
    fn the_step_applies_on_top_of_the_viewer_limit() {
        let (feed, log) = feed_of((1920, 1080), Some((1280, 720)));
        assert_eq!(feed.ladder_view().unwrap().full, (1280, 720));
        feed.set_size_step(1).unwrap();
        picture(&feed, (1920, 1080));
        assert!(log.wait_for(0, (960, 540)));
        // Never below the floor: a deeper step keeps the deepest allowed size.
        feed.set_size_step(4).unwrap();
        picture(&feed, (1920, 1080));
        std::thread::sleep(Duration::from_millis(50));
        assert!(lock(&log.0).iter().all(|s| *s == (960, 540)));
    }

    #[test]
    fn a_step_set_before_the_stream_applies_to_it() {
        let log = Arc::new(SizeLog::default());
        let feed = ScreenFeed::new(log.clone());
        assert!(
            feed.ladder_view().is_none(),
            "no view before the codec limits"
        );
        feed.set_size_step(2).unwrap();
        assert_eq!(feed.size_step(), 2);
        let stream = feed
            .inner
            .make_stream(Desktop::X11, StreamArea::Window(1), 60, false);
        feed.inner.frames.set_live_id(Some(stream.0.id));
        {
            let mut main = lock(&feed.inner.main);
            main.limits = Some(LIMITS);
            main.panel_pixels = (2560, 1440);
            main.stream = Some(stream);
        }
        assert_eq!(feed.ladder_view().unwrap().step, 2);
        picture(&feed, (2560, 1440));
        assert!(log.wait_for(0, (1696, 954)));
    }

    #[test]
    fn the_viewer_limit_applies_to_the_running_stream() {
        let (feed, log) = feed_of((1920, 1080), None);
        picture(&feed, (1920, 1080));
        assert!(log.wait_for(0, (1920, 1080)));
        // A smaller viewer: the still picture comes again at the new size.
        let seen = log.count();
        feed.set_size_limit(Some((1280, 720))).unwrap();
        assert!(log.wait_for(seen, (1280, 720)));
        assert_eq!(feed.ladder_view().unwrap().full, (1280, 720));
        // New pictures follow it, together with a ladder step.
        feed.set_size_step(1).unwrap();
        picture(&feed, (1920, 1080));
        assert!(log.wait_for(seen, (960, 540)));
        // The viewer grows again: the latest picture comes back larger.
        let seen = log.count();
        feed.set_size_limit(None).unwrap();
        assert!(log.wait_for(seen, (1440, 810)));
        // The same limit again changes nothing: whatever comes (the frame pacer repeats a
        // still picture) has the size it had.
        let seen = log.count();
        feed.set_size_limit(None).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(lock(&log.0).iter().skip(seen).all(|s| *s == (1440, 810)));
        // A stream prepared later keeps the limit in force.
        assert_eq!(lock(&feed.inner.main).next_size_limit, None);
    }

    #[test]
    fn a_kept_picture_of_an_old_stream_is_not_sent_again() {
        let (feed, log) = feed_of((1920, 1080), None);
        feed.set_size_step(1).unwrap();
        picture(&feed, (1920, 1080));
        assert!(log.wait_for(0, (1440, 810)));
        feed.unhook_feed();
        let seen = log.count();
        feed.set_size_step(0).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(log.count(), seen);
    }
}
