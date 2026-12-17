//! The seam between [`ClipboardSync`](crate::ClipboardSync) and a display server's clipboard:
//! one [`ClipboardBackend`] per kind of desktop (on Windows the system clipboard).

use std::sync::Arc;

/// Called (from the backend's thread) when another program takes the clipboard.
pub(crate) type Listener = Arc<dyn Fn() + Send + Sync>;

/// Content to offer: each type name (MIME type or X11 target) with its bytes.
pub(crate) type Offer = Vec<(String, Arc<Vec<u8>>)>;

/// Why a read failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// The content is larger than the limit asked for.
    TooLarge,
    /// The owner did not answer in time, or the connection failed.
    Failed(String),
}

/// One display server's clipboard. Calls block until the server (and the clipboard owner)
/// answer, never longer than a few seconds.
pub(crate) trait ClipboardBackend: Send + Sync {
    /// Type names the clipboard offers now; empty when it is empty.
    fn types(&self) -> Result<Vec<String>, String>;
    /// The content in one type, at most `limit` bytes; `None` when the owner refuses it.
    fn read(&self, type_name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError>;
    /// Takes the clipboard with this content. Own writes are not reported to the listener.
    fn write(&self, offer: Offer) -> Result<(), String>;
    /// Sets the change listener.
    fn set_listener(&self, listener: Option<Listener>);
}

/// Opens the clipboard of a desktop.
pub(crate) fn open(desktop: &polter_desktop::Desktop) -> Result<Arc<dyn ClipboardBackend>, String> {
    use polter_desktop::Desktop;
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => Ok(Arc::new(super::x11::X11Clipboard::open()?)),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => Ok(Arc::new(super::wayland::DataControlClipboard::open()?)),
        #[cfg(target_os = "linux")]
        Desktop::Portal => Ok(Arc::new(super::portal::PortalClipboard::open()?)),
        #[cfg(target_os = "windows")]
        Desktop::Windows => Ok(Arc::new(crate::windows::WinClipboard::open()?)),
        Desktop::Unsupported(why) => Err(why.clone()),
    }
}

/// A non-blocking pipe used to wake a backend thread.
#[cfg(target_os = "linux")]
pub(crate) fn wake_pipe() -> std::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid array of two ints for the call to fill.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    use std::os::fd::FromRawFd;
    // SAFETY: both descriptors were just created by pipe2 and are owned by nothing else.
    Ok(unsafe {
        (
            std::os::fd::OwnedFd::from_raw_fd(fds[0]),
            std::os::fd::OwnedFd::from_raw_fd(fds[1]),
        )
    })
}

/// Waits until one of `fds` is readable or `timeout_ms` passes; returns which are readable.
#[cfg(target_os = "linux")]
pub(crate) fn wait_readable(fds: &[i32], timeout_ms: i32) -> Vec<bool> {
    let mut polls: Vec<libc::pollfd> = fds
        .iter()
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    // SAFETY: `polls` is a valid, initialized array of `polls.len()` pollfd structures.
    let n = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, timeout_ms) };
    if n <= 0 {
        return vec![false; fds.len()];
    }
    polls.iter().map(|p| p.revents != 0).collect()
}

/// Empties a non-blocking wake pipe.
#[cfg(target_os = "linux")]
pub(crate) fn drain_pipe(fd: i32) {
    let mut buf = [0u8; 64];
    // SAFETY: `buf` is valid for `buf.len()` bytes; the fd is non-blocking.
    while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
}

/// Writes one byte to a wake pipe.
#[cfg(target_os = "linux")]
pub(crate) fn poke_pipe(fd: i32) {
    let byte = 1u8;
    // SAFETY: writes one byte from a valid buffer; a full pipe already wakes the reader.
    let _ = unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
}
