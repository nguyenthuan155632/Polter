//! The seam between `ScreenFeed` and the capture backends (X11, wlroots screencopy and the
//! desktop portal on Linux, `polter-win-media`'s capture on Windows). A backend runs its own
//! thread and reports through [`SourceEvents`]. The [`Control`] and [`Worker`] helpers of the
//! Linux backends are Linux only.

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::Duration;

use polter_desktop::{Desktop, Output};

use crate::error::MediaError;
use crate::pixel::PixelBuffer;
use crate::policy::CursorReport;

/// Settings a backend starts with; both can change while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceOptions {
    /// Most pictures per second to deliver.
    pub fps: i64,
    /// Draw the cursor into the picture.
    pub show_cursor: bool,
}

/// What a running backend reports. Called on the backend's thread.
pub(crate) trait SourceEvents: Send + Sync {
    /// A new picture of the whole output (or window), in BGRX at its pixel size (a texture on Windows),
    /// taken at `timestamp_ns` (`CLOCK_MONOTONIC`; the performance counter on Windows).
    fn frame(&self, image: PixelBuffer, timestamp_ns: i64);
    /// The viewer's cursor should change.
    fn cursor(&self, report: CursorReport);
    /// The output (or window) now has this pixel size; the next frames have it.
    fn resized(&self, width: usize, height: usize);
    /// The backend stopped for good (output gone, display server gone, protocol error). No
    /// event follows.
    fn failed(&self, error: MediaError);
}

/// A running backend. Dropping it stops it too.
pub(crate) trait CaptureSource: Send {
    /// Changes the frame rate limit.
    fn set_fps(&self, fps: i64);
    /// Starts or stops drawing the cursor into the picture.
    fn set_show_cursor(&self, show: bool);
    /// Stops the backend and waits for its thread.
    fn stop(&mut self);
}

/// Starts the backend of `desktop` on `output`.
pub(crate) fn start_source(
    desktop: &Desktop,
    output: &Output,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => super::x11::start(output, options, events),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => super::wlr::start(output, options, events),
        #[cfg(target_os = "linux")]
        Desktop::Portal => super::portal::start(output, options, events),
        #[cfg(target_os = "windows")]
        Desktop::Windows => crate::windows::source::start(output, options, events),
        Desktop::Unsupported(why) => Err(MediaError::Message(why.clone())),
    }
}

/// Starts the backend of `desktop` on one window: an X11 client window id, on wlroots a
/// toplevel number (`toplevel::list`), on GNOME and KDE a window picked at the computer
/// (`polter_portal::window_picker`); every other desktop answers
/// [`MediaError::WindowNotFound`].
pub(crate) fn start_window_source(
    desktop: &Desktop,
    window: u32,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => super::x11::start_window(None, window, options, events),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => super::ext_capture::start(window, options, events),
        #[cfg(target_os = "linux")]
        Desktop::Portal => super::portal::start_window(window, options, events),
        _ => {
            let _ = (window, options, events);
            Err(MediaError::WindowNotFound)
        }
    }
}

/// Settings shared between a backend handle and its thread, plus a wake-up file descriptor so
/// the thread can sleep in `poll` and still react at once.
#[cfg(target_os = "linux")]
pub(crate) struct Control {
    fps: AtomicI64,
    show_cursor: AtomicBool,
    stopped: AtomicBool,
    wake: OwnedFd,
}

#[cfg(target_os = "linux")]
impl Control {
    pub(crate) fn new(options: SourceOptions) -> Result<Arc<Control>, MediaError> {
        // SAFETY: eventfd has no memory preconditions; the result is checked below.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(MediaError::System(format!(
                "eventfd: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(Arc::new(Control {
            fps: AtomicI64::new(options.fps.max(1)),
            show_cursor: AtomicBool::new(options.show_cursor),
            stopped: AtomicBool::new(false),
            // SAFETY: `fd` is a new descriptor owned by nothing else.
            wake: unsafe { OwnedFd::from_raw_fd(fd) },
        }))
    }

    pub(crate) fn fps(&self) -> i64 {
        self.fps.load(Ordering::SeqCst).max(1)
    }

    /// Shortest gap between two pictures.
    pub(crate) fn frame_interval(&self) -> Duration {
        Duration::from_nanos(1_000_000_000 / self.fps() as u64)
    }

    pub(crate) fn show_cursor(&self) -> bool {
        self.show_cursor.load(Ordering::SeqCst)
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub(crate) fn set_fps(&self, fps: i64) {
        self.fps.store(fps.max(1), Ordering::SeqCst);
        self.wake();
    }

    pub(crate) fn set_show_cursor(&self, show: bool) {
        self.show_cursor.store(show, Ordering::SeqCst);
        self.wake();
    }

    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.wake();
    }

    fn wake(&self) {
        let one: u64 = 1;
        // SAFETY: Writes 8 bytes from a valid u64 to our own eventfd; failure (counter full)
        // still leaves it readable, which is all that matters.
        let _ = unsafe {
            libc::write(
                self.wake.as_raw_fd(),
                std::ptr::addr_of!(one).cast(),
                std::mem::size_of::<u64>(),
            )
        };
    }

    /// Waits until `fd` is readable, the control is poked, or `timeout` passes (`None`:
    /// forever). Returns whether `fd` is readable.
    pub(crate) fn wait(&self, fd: i32, timeout: Option<Duration>) -> Result<bool, MediaError> {
        let mut fds = [
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ms = match timeout {
            None => -1,
            Some(t) => {
                i32::try_from(t.as_millis().max(u128::from(!t.is_zero()))).unwrap_or(i32::MAX)
            }
        };
        // SAFETY: `fds` is a valid array of two pollfd structures.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(MediaError::System(format!("poll: {err}")));
        }
        if fds[1].revents != 0 {
            let mut value: u64 = 0;
            // SAFETY: Reads 8 bytes into a valid u64 from our own non-blocking eventfd.
            let _ = unsafe {
                libc::read(
                    self.wake.as_raw_fd(),
                    std::ptr::addr_of_mut!(value).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
            && fds[0].revents & libc::POLLIN == 0
        {
            return Err(MediaError::Message(
                "The display server closed the connection.".into(),
            ));
        }
        Ok(fds[0].revents & libc::POLLIN != 0)
    }
}

/// A backend thread and its control; stopping joins the thread.
#[cfg(target_os = "linux")]
pub(crate) struct Worker {
    control: Arc<Control>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl Worker {
    pub(crate) fn spawn(
        name: &str,
        control: Arc<Control>,
        body: impl FnOnce() + Send + 'static,
    ) -> Result<Worker, MediaError> {
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(body)
            .map_err(|e| MediaError::System(format!("Cannot start the capture thread: {e}")))?;
        Ok(Worker {
            control,
            thread: Some(thread),
        })
    }
}

#[cfg(target_os = "linux")]
impl CaptureSource for Worker {
    fn set_fps(&self, fps: i64) {
        self.control.set_fps(fps);
    }

    fn set_show_cursor(&self, show: bool) {
        self.control.set_show_cursor(show);
    }

    fn stop(&mut self) {
        self.control.stop();
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}
