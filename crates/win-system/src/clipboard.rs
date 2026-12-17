//! The Windows clipboard: text, HTML (`CF_HTML`) and file lists (`CF_HDROP`), with change
//! notices from `AddClipboardFormatListener` on a message-only window of our own.
//!
//! Another program can hold the clipboard open for a moment (clipboard managers, Office), so
//! every open is retried for about a second before [`ClipboardError::Busy`]. Writes made through
//! [`Clipboard`] are remembered by sequence number and never reported back as changes.
//!
//! Text is written with CRLF line ends (what Windows programs expect) and read back with LF.

use std::cell::RefCell;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, EnumClipboardFormats,
    GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::UI::Shell::DROPFILES;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, TranslateMessage, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
    WM_CLOSE, WM_DESTROY, WNDCLASSEXW,
};

use crate::wide::{from_wide, to_wide};

/// A clipboard failure.
#[derive(Debug)]
pub enum ClipboardError {
    /// Another program kept the clipboard open for the whole retry time.
    Busy,
    /// A system call failed.
    Failed(std::io::Error),
}

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipboardError::Busy => f.write_str("Another program is using the clipboard."),
            ClipboardError::Failed(e) => write!(f, "The clipboard could not be used: {e}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

fn last_failure() -> ClipboardError {
    ClipboardError::Failed(std::io::Error::last_os_error())
}

/// Encodes an HTML fragment as `CF_HTML`: a header of UTF-8 byte offsets, then a small document
/// with the fragment between the `StartFragment`/`EndFragment` markers.
pub fn encode_cf_html(fragment: &str) -> Vec<u8> {
    const HEADER: &str = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\n\
                          StartFragment:0000000000\r\nEndFragment:0000000000\r\n";
    let prefix = "<html>\r\n<body>\r\n<!--StartFragment-->";
    let suffix = "<!--EndFragment-->\r\n</body>\r\n</html>";
    let start_html = HEADER.len();
    let start_fragment = start_html + prefix.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + suffix.len();
    format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\n\
         StartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n\
         {prefix}{fragment}{suffix}"
    )
    .into_bytes()
}

/// Reads `CF_HTML` bytes: the fragment named by the header offsets, else the text between the
/// fragment markers, else the `StartHTML`..`EndHTML` document. Offsets that are out of range or
/// split a UTF-8 sequence are not trusted.
pub fn decode_cf_html(data: &[u8]) -> Option<String> {
    let data = &data[..data.iter().position(|&b| b == 0).unwrap_or(data.len())];
    let header_end = data.iter().position(|&b| b == b'<').unwrap_or(data.len());
    let header = String::from_utf8_lossy(&data[..header_end]);
    let field = |name: &str| -> Option<usize> {
        header
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                (k.trim() == name).then(|| v.trim().parse::<i64>().ok())?
            })
            .and_then(|v| usize::try_from(v).ok())
    };
    let slice = |a: Option<usize>, b: Option<usize>| -> Option<String> {
        let (a, b) = (a?, b?);
        if a > b || b > data.len() || a < header_end {
            return None;
        }
        std::str::from_utf8(&data[a..b]).ok().map(str::to_string)
    };
    if let Some(s) = slice(field("StartFragment"), field("EndFragment")) {
        return Some(s);
    }
    let text = String::from_utf8_lossy(data);
    const OPEN: &str = "<!--StartFragment-->";
    const CLOSE: &str = "<!--EndFragment-->";
    if let (Some(a), Some(b)) = (text.find(OPEN), text.rfind(CLOSE)) {
        if a + OPEN.len() <= b {
            return Some(text[a + OPEN.len()..b].to_string());
        }
    }
    if let Some(s) = slice(field("StartHTML"), field("EndHTML")) {
        return Some(s);
    }
    (header_end < data.len()).then(|| String::from_utf8_lossy(&data[header_end..]).into_owned())
}

/// Encodes a `CF_HDROP` block: `DROPFILES` with wide names, each NUL-terminated, then a NUL.
pub fn encode_hdrop(paths: &[PathBuf]) -> Vec<u8> {
    let header = size_of::<DROPFILES>();
    let mut units: Vec<u16> = Vec::new();
    for p in paths {
        units.extend(to_wide(p.as_os_str()));
    }
    units.push(0);
    let mut out = vec![0u8; header];
    let drop = DROPFILES {
        pFiles: header as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: 0,
        fWide: 1,
    };
    // SAFETY: `out` has exactly `size_of::<DROPFILES>()` bytes; an unaligned write is used.
    unsafe { std::ptr::write_unaligned(out.as_mut_ptr() as *mut DROPFILES, drop) };
    for u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Reads a `CF_HDROP` block (wide or ANSI names), checking every offset against its size.
pub fn decode_hdrop(data: &[u8]) -> Vec<PathBuf> {
    let header = size_of::<DROPFILES>();
    if data.len() < header {
        return Vec::new();
    }
    // SAFETY: at least `header` bytes are present; an unaligned read is used.
    let drop = unsafe { std::ptr::read_unaligned(data.as_ptr() as *const DROPFILES) };
    let start = drop.pFiles as usize;
    if start > data.len() {
        return Vec::new();
    }
    let body = &data[start..];
    let names: Vec<String> = if drop.fWide != 0 {
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        units
            .split(|&u| u == 0)
            .take_while(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    } else {
        body.split(|&b| b == 0)
            .take_while(|s| !s.is_empty())
            .map(ansi_to_string)
            .collect()
    };
    names.into_iter().map(PathBuf::from).collect()
}

fn ansi_to_string(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    let Ok(len) = i32::try_from(bytes.len()) else {
        return String::new();
    };
    // SAFETY: sizes are passed with the buffers; the first call only measures.
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut out = vec![0u16; n as usize];
        MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, out.as_mut_ptr(), n);
        String::from_utf16_lossy(&out)
    }
}

/// `text` with every lone LF turned into CRLF.
pub fn to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    let mut prev = '\0';
    for c in text.chars() {
        if c == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(c);
        prev = c;
    }
    out
}

/// `text` with every CRLF turned into LF.
pub fn from_crlf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn registered_format(name: &str) -> u32 {
    let w = to_wide(name);
    // SAFETY: `w` is a NUL-terminated wide string.
    unsafe { RegisterClipboardFormatW(w.as_ptr()) }
}

/// The `HTML Format` clipboard format.
pub fn html_format() -> u32 {
    registered_format("HTML Format")
}

/// The clipboard's sequence number; it changes with every change of the content.
pub fn sequence_number() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetClipboardSequenceNumber() }
}

/// An open clipboard, closed on drop.
struct Opened;

impl Opened {
    /// Opens the clipboard for `owner`, retrying for about a second while another program has it.
    fn open(owner: HWND) -> Result<Opened, ClipboardError> {
        for attempt in 0..40u64 {
            // SAFETY: `owner` is null or our own live window.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Opened);
            }
            std::thread::sleep(Duration::from_millis(5 + attempt.min(20)));
        }
        Err(ClipboardError::Busy)
    }

    fn bytes(&self, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open; the global block is locked while it is copied and its
        // size is taken from GlobalSize.
        unsafe {
            if IsClipboardFormatAvailable(format) == 0 {
                return None;
            }
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return None;
            }
            let size = GlobalSize(handle as HGLOBAL);
            let ptr = GlobalLock(handle as HGLOBAL) as *const u8;
            if ptr.is_null() {
                return None;
            }
            let out = std::slice::from_raw_parts(ptr, size).to_vec();
            GlobalUnlock(handle as HGLOBAL);
            Some(out)
        }
    }

    fn put(&self, format: u32, data: &[u8]) -> Result<(), ClipboardError> {
        // SAFETY: a new movable block of `data.len()` bytes is filled while locked, then handed
        // to the clipboard, which owns it after a successful SetClipboardData; on failure it is
        // freed here.
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1));
            if block.is_null() {
                return Err(last_failure());
            }
            let ptr = GlobalLock(block) as *mut u8;
            if ptr.is_null() {
                GlobalFree(block);
                return Err(last_failure());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            GlobalUnlock(block);
            if SetClipboardData(format, block as HANDLE).is_null() {
                let err = last_failure();
                GlobalFree(block);
                return Err(err);
            }
        }
        Ok(())
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened by this thread.
        unsafe { CloseClipboard() };
    }
}

fn wide_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2 + 2);
    for u in text.encode_utf16().chain(std::iter::once(0)) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// What is on the clipboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    /// Plain text (LF line ends).
    pub text: Option<String>,
    /// The HTML fragment.
    pub html: Option<String>,
    /// Copied files and folders.
    pub files: Vec<PathBuf>,
    /// Whether a picture is on the clipboard.
    pub image: bool,
}

/// Reads the clipboard; `owner` may be null.
fn read_all(owner: HWND) -> Result<Contents, ClipboardError> {
    let open = Opened::open(owner)?;
    let text = open.bytes(CF_UNICODETEXT as u32).map(|b| {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        from_crlf(&from_wide(&units))
    });
    let html = open.bytes(html_format()).and_then(|b| decode_cf_html(&b));
    let files = open
        .bytes(CF_HDROP as u32)
        .map(|b| decode_hdrop(&b))
        .unwrap_or_default();
    let png = registered_format("PNG");
    let mut image = false;
    let mut format = 0u32;
    loop {
        // SAFETY: the clipboard is open.
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            break;
        }
        if format == CF_DIB as u32
            || format == CF_DIBV5 as u32
            || format == CF_BITMAP as u32
            || format == png
        {
            image = true;
        }
    }
    drop(open);
    Ok(Contents {
        text,
        html,
        files,
        image,
    })
}

/// The change callback, kept on the window's thread.
type ChangeHandler = Box<dyn FnMut(u32)>;

thread_local! {
    static ON_CHANGE: RefCell<Option<ChangeHandler>> = const { RefCell::new(None) };
    static OWN: RefCell<Option<Arc<OwnWrites>>> = const { RefCell::new(None) };
    static REPORTED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// What this process wrote: the sequence number after its last write, and how many writes are
/// running (a change notice that arrives during a write is looked at again once it is done).
#[derive(Default)]
struct OwnWrites {
    last: AtomicU32,
    writing: AtomicUsize,
}

/// Posted to ourselves to look at a change notice again after our own write finished.
const WM_RECHECK: u32 = 0x8000 + 1;

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE | WM_RECHECK => {
            let own = OWN.with(|o| o.borrow().clone());
            if let Some(own) = &own {
                if own.writing.load(Ordering::SeqCst) > 0 {
                    std::thread::sleep(Duration::from_millis(1));
                    // SAFETY: our own window.
                    unsafe { PostMessageW(hwnd, WM_RECHECK, 0, 0) };
                    return 0;
                }
            }
            let seq = sequence_number();
            let mine = own.is_some_and(|o| o.last.load(Ordering::SeqCst) == seq);
            if !mine && REPORTED.get() != seq {
                REPORTED.set(seq);
                ON_CHANGE.with(|c| {
                    if let Some(f) = c.borrow_mut().as_mut() {
                        f(seq);
                    }
                });
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: our own window, on its own thread.
            unsafe {
                RemoveClipboardFormatListener(hwnd);
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        // SAFETY: default handling with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The clipboard, with a message-only window that owns our writes and hears every change.
///
/// The window lives on a thread of its own, so the change callback runs there. Reads and writes
/// may be called from any thread.
pub struct Clipboard {
    hwnd: usize,
    own: Arc<OwnWrites>,
    thread: Option<JoinHandle<()>>,
}

impl Clipboard {
    /// Creates the window and starts listening. `on_change` gets the new sequence number of
    /// every change not made through this `Clipboard`.
    pub fn new(on_change: Option<Box<dyn FnMut(u32) + Send>>) -> Result<Clipboard, ClipboardError> {
        let own = Arc::new(OwnWrites::default());
        let own_thread = own.clone();
        let (tx, rx) = mpsc::channel::<Result<usize, std::io::Error>>();
        let thread = std::thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                let class = to_wide("PolterClipboardWindow");
                // SAFETY: the class and window use our window procedure and static strings;
                // the message loop runs until WM_DESTROY posts the quit message.
                unsafe {
                    let instance = GetModuleHandleW(std::ptr::null());
                    let wc = WNDCLASSEXW {
                        cbSize: size_of::<WNDCLASSEXW>() as u32,
                        lpfnWndProc: Some(window_proc),
                        hInstance: instance,
                        lpszClassName: class.as_ptr(),
                        ..std::mem::zeroed()
                    };
                    RegisterClassExW(&wc);
                    let hwnd = CreateWindowExW(
                        0,
                        class.as_ptr(),
                        class.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        instance,
                        std::ptr::null(),
                    );
                    if hwnd.is_null() {
                        let _ = tx.send(Err(std::io::Error::last_os_error()));
                        return;
                    }
                    if AddClipboardFormatListener(hwnd) == 0 {
                        let _ = tx.send(Err(std::io::Error::last_os_error()));
                        DestroyWindow(hwnd);
                        return;
                    }
                    OWN.with(|o| *o.borrow_mut() = Some(own_thread));
                    if let Some(f) = on_change {
                        ON_CHANGE.with(|c| *c.borrow_mut() = Some(f));
                    }
                    let _ = tx.send(Ok(hwnd as usize));
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    ON_CHANGE.with(|c| *c.borrow_mut() = None);
                }
            })
            .map_err(ClipboardError::Failed)?;
        let hwnd = rx
            .recv()
            .map_err(|_| ClipboardError::Failed(std::io::Error::other("clipboard thread ended")))?
            .map_err(ClipboardError::Failed)?;
        Ok(Clipboard {
            hwnd,
            own,
            thread: Some(thread),
        })
    }

    fn owner(&self) -> HWND {
        self.hwnd as HWND
    }

    /// Everything readable on the clipboard.
    pub fn contents(&self) -> Result<Contents, ClipboardError> {
        read_all(self.owner())
    }

    /// The plain text, `None` when there is none.
    pub fn text(&self) -> Result<Option<String>, ClipboardError> {
        Ok(self.contents()?.text)
    }

    /// The HTML fragment, `None` when there is none.
    pub fn html(&self) -> Result<Option<String>, ClipboardError> {
        Ok(self.contents()?.html)
    }

    /// The copied files, empty when there are none.
    pub fn files(&self) -> Result<Vec<PathBuf>, ClipboardError> {
        Ok(self.contents()?.files)
    }

    fn write(
        &self,
        fill: impl FnOnce(&Opened) -> Result<(), ClipboardError>,
    ) -> Result<(), ClipboardError> {
        self.own.writing.fetch_add(1, Ordering::SeqCst);
        let result = (|| {
            let open = Opened::open(self.owner())?;
            // SAFETY: the clipboard is open with our window as the owner.
            if unsafe { EmptyClipboard() } == 0 {
                return Err(last_failure());
            }
            let result = fill(&open);
            drop(open);
            result
        })();
        // The notice of this write is sent when the clipboard closes; the window thread waits
        // for `writing` to drop before it compares sequence numbers.
        self.own.last.store(sequence_number(), Ordering::SeqCst);
        self.own.writing.fetch_sub(1, Ordering::SeqCst);
        result
    }

    /// Replaces the clipboard with plain text.
    pub fn set_text(&self, text: &str) -> Result<(), ClipboardError> {
        self.set_content(None, Some(text))
    }

    /// Replaces the clipboard with HTML and/or text.
    pub fn set_content(
        &self,
        html: Option<&str>,
        text: Option<&str>,
    ) -> Result<(), ClipboardError> {
        self.write(|open| {
            if let Some(t) = text {
                open.put(CF_UNICODETEXT as u32, &wide_bytes(&to_crlf(t)))?;
            }
            if let Some(h) = html {
                let mut data = encode_cf_html(h);
                data.push(0);
                open.put(html_format(), &data)?;
            }
            Ok(())
        })
    }

    /// Replaces the clipboard with a list of files, marked for copy (not move) on paste.
    pub fn set_files(&self, paths: &[PathBuf]) -> Result<(), ClipboardError> {
        self.write(|open| {
            open.put(CF_HDROP as u32, &encode_hdrop(paths))?;
            // DROPEFFECT_COPY, so a paste in Explorer copies the files.
            open.put(
                registered_format("Preferred DropEffect"),
                &1u32.to_le_bytes(),
            )
        })
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: our window; WM_CLOSE makes its thread remove the listener and quit.
        unsafe { PostMessageW(self.owner(), WM_CLOSE, 0, 0) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cf_html_offsets_are_utf8_bytes() {
        let frag = "<b>Tiếng Việt</b> 😀";
        let data = encode_cf_html(frag);
        let text = std::str::from_utf8(&data).unwrap();
        let field = |name: &str| -> usize {
            let at = text.find(name).unwrap() + name.len() + 1;
            text[at..at + 10].parse().unwrap()
        };
        assert_eq!(
            &data[field("StartFragment")..field("EndFragment")],
            frag.as_bytes()
        );
        assert_eq!(field("EndHTML"), data.len());
        assert!(text[field("StartHTML")..].starts_with("<html>"));
        assert_eq!(decode_cf_html(&data).as_deref(), Some(frag));
    }

    #[test]
    fn cf_html_with_bad_offsets_falls_back_to_markers() {
        let raw = "Version:0.9\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:0000099999\r\n\
                   EndFragment:0000999999\r\n<html><body><!--StartFragment-->ok<!--EndFragment--></body></html>\0junk";
        assert_eq!(decode_cf_html(raw.as_bytes()).as_deref(), Some("ok"));
        // An offset inside a multi-byte character is not trusted.
        let s = "Version:0.9\r\nStartFragment:0000000045\r\nEndFragment:0000000047\r\n<p>ệ</p>";
        let _ = decode_cf_html(s.as_bytes());
        assert_eq!(decode_cf_html(b"Version:0.9\r\n"), None);
    }

    #[test]
    fn hdrop_round_trip() {
        let paths = vec![
            PathBuf::from(r"C:\Users\me\Tài liệu\a.txt"),
            PathBuf::from(r"\\server\share\b 😀.png"),
        ];
        let data = encode_hdrop(&paths);
        assert_eq!(decode_hdrop(&data), paths);
        assert!(decode_hdrop(&data[..10]).is_empty());
        let mut bad = data.clone();
        bad[0] = 0xFF;
        bad[1] = 0xFF;
        assert!(decode_hdrop(&bad).is_empty());
    }

    #[test]
    fn line_ends() {
        assert_eq!(to_crlf("a\nb\r\nc\n"), "a\r\nb\r\nc\r\n");
        assert_eq!(from_crlf("a\r\nb\r\n"), "a\nb\n");
    }
}
