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
use crate::feed::{FrameQueue, OPENING_REPUSH_NS};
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
}

struct CaptureInner {
    weak_self: Weak<CaptureInner>,
    frames: Arc<FrameQueue>,
    main: Mutex<MainState>,
    pending: Mutex<Option<(PixelBuffer, i64)>>,
    #[cfg(target_os = "linux")]
    scaler: Mutex<BufferPool>,
    opening_timer: Mutex<Option<QueueTimer>>,
    cursor: Mutex<CursorReport>,
    trace: Mutex<Option<Arc<FrameJournal>>>,
    on_feed_stopped: Mutex<Option<Callback>>,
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
            }),
            pending: Mutex::new(None),
            #[cfg(target_os = "linux")]
            scaler: Mutex::new(BufferPool::default()),
            opening_timer: Mutex::new(None),
            cursor: Mutex::new(CursorReport::Shape("default")),
            trace: Mutex::new(None),
            on_feed_stopped: Mutex::new(None),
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
        *lock(&self.inner.cursor)
    }

    /// The viewer reported a picture: stop keeping the first frame for idle re-pushes.
    pub fn viewer_painted(&self) {
        self.inner.frames.viewer_painted();
    }

    /// Drops buffered frames and pending re-pushes.
    pub fn stop(&self) {
        lock(&self.inner.pending).take();
        lock(&self.inner.opening_timer).take();
        self.inner.frames.stop();
    }

    /// Takes the stream out of the capture so frames from it are ignored.
    pub fn unhook_feed(&self) -> Option<CaptureStream> {
        let current = lock(&self.inner.main).stream.take();
        self.inner.frames.set_live_id(None);
        current
    }

    /// Resets frame state before a new stream starts; the next frame is a key frame.
    pub fn clear_frame_state(&self) {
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

    /// Records the largest capture size the viewer can show. The running stream keeps its
    /// size; the limit applies from the next prepared stream.
    pub fn set_size_limit(&self, size_limit: Option<(i64, i64)>) -> Result<(), MediaError> {
        lock(&self.inner.main).next_size_limit = Some(size_limit);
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
                Some(limits) => fit_pixels(pixels.0, pixels.1, fps, limits, main.size_limit),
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
/// [`MediaError::WindowNotFound`] for a missing window and for any window outside X11.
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

/// The X11 desktop and the pixel size of client window `window`.
#[cfg(target_os = "linux")]
fn find_window(window: u32) -> Result<(Desktop, u32, u32), MediaError> {
    let desktop = polter_desktop::detect();
    if desktop != Desktop::X11 {
        return Err(MediaError::WindowNotFound);
    }
    let (width, height) =
        super::x11::window_size(None, window)?.ok_or(MediaError::WindowNotFound)?;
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

    /// Takes a backend picture: scales it to the negotiated size and leaves it for the capture
    /// queue. A picture still waiting there is replaced, so a slow encoder or transport skips
    /// pictures instead of falling behind.
    fn deliver(&self, stream_id: usize, image: PixelBuffer, timestamp_ns: i64) {
        let target = {
            let main = lock(&self.main);
            if main.stream.as_ref().is_none_or(|s| s.0.id != stream_id) {
                return;
            }
            main.limits.map(|limits| {
                fit_pixels(
                    image.width() as i64,
                    image.height() as i64,
                    main.fps,
                    limits,
                    main.size_limit,
                )
            })
        };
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

    /// The picture at the negotiated size: scaled in memory on Linux.
    #[cfg(target_os = "linux")]
    fn resize(&self, image: &PixelBuffer, width: usize, height: usize) -> PixelBuffer {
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
                eprintln!("Screen capture stopped: {error}");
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
