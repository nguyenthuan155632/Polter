//! Clipboard through org.freedesktop.portal.Clipboard: the session can own the clipboard
//! (serving data when an application pastes) and read what others copied.

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::dbus::{lock, Message, Value, CALL_TIMEOUT};
use crate::session::{bus_error, Shared, CLIPBOARD, DEST, PATH};
use crate::{Error, Event, Session};

/// Text types offered when the session sets text, best first.
const TEXT_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// Largest clipboard content read.
const READ_LIMIT: usize = 64 << 20;
/// Time an application gets to take or deliver clipboard data.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct ClipState {
    /// What this session offers, by MIME type.
    offer: Mutex<Vec<(String, Arc<Vec<u8>>)>>,
    /// MIME types of the current clipboard, and whether this session owns it.
    current: Mutex<(Vec<String>, bool)>,
    /// Count of finished transfers to applications, for paste ordering.
    served: Mutex<u64>,
    cv: Condvar,
}

impl ClipState {
    pub(crate) fn wake(&self) {
        self.cv.notify_all();
    }

    pub(crate) fn owner_changed(&self, shared: &Shared, options: Option<&Value>) {
        let mime_types = options
            .and_then(|o| o.get("mime_types"))
            .map(Value::string_list)
            .unwrap_or_default();
        let ours = options
            .and_then(|o| o.get("session_is_owner"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        *lock(&self.current) = (mime_types.clone(), ours);
        shared.emit(Event::ClipboardChanged { mime_types, ours });
    }

    /// An application pastes what this session offers: write it on a separate thread, since
    /// the bus reader thread must not wait for replies.
    pub(crate) fn transfer(&self, shared: &Arc<Shared>, mime: String, serial: u32) {
        let data = lock(&self.offer)
            .iter()
            .find(|(m, _)| *m == mime)
            .map(|(_, d)| Arc::clone(d));
        let shared = Arc::clone(shared);
        let _ = std::thread::Builder::new()
            .name("polter-clipboard".into())
            .spawn(move || {
                let Some(bus) = shared.bus.get() else {
                    return;
                };
                let session = lock(&shared.session_path).clone();
                let ok = data.is_some_and(|data| {
                    let reply = bus.call(
                        Message::call(
                            DEST,
                            PATH,
                            CLIPBOARD,
                            "SelectionWrite",
                            vec![Value::path(&session), Value::U32(serial)],
                        ),
                        CALL_TIMEOUT,
                    );
                    reply
                        .ok()
                        .and_then(|r| r.fd(0))
                        .is_some_and(|fd| write_fd(fd, &data, TRANSFER_TIMEOUT).is_ok())
                });
                let _ = bus.call(
                    Message::call(
                        DEST,
                        PATH,
                        CLIPBOARD,
                        "SelectionWriteDone",
                        vec![Value::path(&session), Value::U32(serial), Value::Bool(ok)],
                    ),
                    CALL_TIMEOUT,
                );
                *lock(&shared.clip.served) += 1;
                shared.clip.cv.notify_all();
            });
    }

    pub(crate) fn served(&self) -> u64 {
        *lock(&self.served)
    }

    /// Waits until more than `count` transfers finished; false on timeout.
    pub(crate) fn wait_served(&self, count: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut served = lock(&self.served);
        while *served <= count {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            served = self
                .cv
                .wait_timeout(served, deadline - now)
                .map(|(g, _)| g)
                .unwrap_or_else(|e| e.into_inner().0);
        }
        true
    }
}

fn poll_fd(fd: &OwnedFd, events: libc::c_short, deadline: Instant) -> std::io::Result<()> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let n = unsafe { libc::poll(&mut p, 1, left.as_millis().min(i32::MAX as u128) as i32) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n > 0 {
            return Ok(());
        }
    }
}

fn set_nonblocking(fd: &OwnedFd) {
    // SAFETY: fcntl on a descriptor we own.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

/// Writes all of `data` to a pipe, giving up after `timeout`; closes the pipe.
fn write_fd(fd: OwnedFd, mut data: &[u8], timeout: Duration) -> std::io::Result<()> {
    set_nonblocking(&fd);
    let deadline = Instant::now() + timeout;
    while !data.is_empty() {
        poll_fd(&fd, libc::POLLOUT, deadline)?;
        // SAFETY: writing from a valid slice to a descriptor we own.
        let n = unsafe { libc::write(fd.as_raw_fd(), data.as_ptr().cast(), data.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if matches!(
                e.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(e);
        }
        data = &data[n as usize..];
    }
    Ok(())
}

/// Reads a pipe to its end, up to `limit` bytes, giving up after `timeout`.
fn read_fd(fd: OwnedFd, limit: usize, timeout: Duration) -> std::io::Result<Vec<u8>> {
    set_nonblocking(&fd);
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        poll_fd(&fd, libc::POLLIN, deadline)?;
        // SAFETY: reading into a valid buffer from a descriptor we own.
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if matches!(
                e.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Ok(out);
        }
        if out.len() + n as usize > limit {
            return Err(std::io::Error::other("clipboard content too large"));
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
}

impl Session {
    /// Whether the desktop shares its clipboard with this session.
    pub fn clipboard_available(&self) -> bool {
        self.clipboard
    }

    fn check_clipboard(&self) -> Result<(), Error> {
        self.check_open()?;
        if self.clipboard {
            Ok(())
        } else {
            Err(Error::ClipboardUnavailable)
        }
    }

    /// Takes the clipboard, offering `items` (MIME type, content).
    pub fn set_clipboard(&self, items: Vec<(String, Vec<u8>)>) -> Result<(), Error> {
        self.check_clipboard()?;
        let types: Vec<String> = items.iter().map(|(m, _)| m.clone()).collect();
        *lock(&self.shared.clip.offer) = items.into_iter().map(|(m, d)| (m, Arc::new(d))).collect();
        self.bus
            .call(
                Message::call(
                    DEST,
                    PATH,
                    CLIPBOARD,
                    "SetSelection",
                    vec![
                        Value::path(&self.path),
                        Value::dict([("mime_types", Value::strings(&types))]),
                    ],
                ),
                CALL_TIMEOUT,
            )
            .map_err(bus_error)?;
        Ok(())
    }

    /// Takes the clipboard with text.
    pub fn set_clipboard_text(&self, text: &str) -> Result<(), Error> {
        self.set_clipboard(
            TEXT_TYPES
                .iter()
                .map(|m| (m.to_string(), text.as_bytes().to_vec()))
                .collect(),
        )
    }

    /// MIME types of the current clipboard content, as last announced by the desktop.
    pub fn clipboard_mime_types(&self) -> Vec<String> {
        lock(&self.shared.clip.current).0.clone()
    }

    /// What this session offers now.
    pub(crate) fn clipboard_offer(&self) -> Vec<(String, Vec<u8>)> {
        lock(&self.shared.clip.offer)
            .iter()
            .map(|(m, d)| (m.clone(), d.as_ref().clone()))
            .collect()
    }

    /// Whether this session owns the clipboard now.
    pub(crate) fn clipboard_is_ours(&self) -> bool {
        lock(&self.shared.clip.current).1
    }

    /// Reads the clipboard content of one MIME type.
    pub fn read_clipboard(&self, mime: &str) -> Result<Vec<u8>, Error> {
        self.check_clipboard()?;
        let reply = self
            .bus
            .call(
                Message::call(
                    DEST,
                    PATH,
                    CLIPBOARD,
                    "SelectionRead",
                    vec![Value::path(&self.path), Value::str(mime)],
                ),
                CALL_TIMEOUT,
            )
            .map_err(bus_error)?;
        let fd = reply
            .fd(0)
            .ok_or_else(|| Error::Portal("SelectionRead returned no data".into()))?;
        read_fd(fd, READ_LIMIT, TRANSFER_TIMEOUT)
            .map_err(|e| Error::Portal(format!("reading the clipboard failed: {e}")))
    }

    /// Reads the clipboard as text; `None` when it holds no text.
    pub fn clipboard_text(&self) -> Result<Option<String>, Error> {
        self.check_clipboard()?;
        let types = self.clipboard_mime_types();
        let Some(mime) = TEXT_TYPES
            .iter()
            .chain(["STRING", "TEXT", "text/plain;charset=UTF-8"].iter())
            .find(|t| types.iter().any(|m| m == *t))
        else {
            return Ok(None);
        };
        let bytes = self.read_clipboard(mime)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: valid out array of two descriptors.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        // SAFETY: pipe2 returned two fresh descriptors we now own.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn pipe_roundtrip_larger_than_buffer() {
        let (r, w) = pipe();
        let data: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let copy = data.clone();
        let t = std::thread::spawn(move || write_fd(w, &copy, Duration::from_secs(5)));
        let got = read_fd(r, READ_LIMIT, Duration::from_secs(5)).unwrap();
        t.join().unwrap().unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn stalled_reader_times_out() {
        let (_r, w) = pipe();
        let data = vec![0u8; 1 << 20];
        let started = Instant::now();
        assert!(write_fd(w, &data, Duration::from_millis(200)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        let (r, _w) = pipe();
        assert!(read_fd(r, 10, Duration::from_millis(100)).is_err());
    }
}
