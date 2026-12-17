//! The clipboard side of [`ClipboardSync`] on Linux, over a [`ClipboardBackend`].
//!
//! Unlike the macOS version it is `Send`: changes are announced from a watcher thread, so the
//! callback must be `Send` too.

use super::*;
use crate::error::TransferError;
#[cfg(test)]
use crate::linux::backend::ReadError;
use crate::linux::backend::{self, ClipboardBackend, Offer};
use crate::linux::files;
use crate::paths::{self, CLIPBOARD_TEXT_LIMIT};
use crate::upload::{PastedFile, PlatformTransfer};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Condvar;

/// Called with each clipboard event's JSON, from the watcher thread.
pub type ClipboardCallback = Box<dyn Fn(&str) + Send>;

/// Plain text types, in order of preference.
const TEXT_TYPES: [&str; 4] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
];
/// Types offered for plain text we put on the clipboard.
const TEXT_OFFER: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];
const HTML: &str = "text/html";
const URI_LIST: &str = "text/uri-list";
const GNOME_FILES: &str = "x-special/gnome-copied-files";
/// Largest file list read.
const FILE_LIST_LIMIT: usize = 1024 * 1024;
/// Largest image file also offered as image data.
const IMAGE_OFFER_LIMIT: u64 = 64 * 1024 * 1024;
/// Types that describe a selection rather than hold content.
const META_TYPES: [&str; 6] = [
    "TARGETS",
    "TIMESTAMP",
    "MULTIPLE",
    "SAVE_TARGETS",
    "DELETE",
    "INSERT_SELECTION",
];

#[derive(Default)]
struct Watch {
    changed: bool,
    running: bool,
    stop: bool,
}

struct Inner {
    transfer: PlatformTransfer,
    backend: Option<Arc<dyn ClipboardBackend>>,
    problem: Option<String>,
    downloads: DownloadRegistry,
    announce_change: Mutex<Option<ClipboardCallback>>,
    watch: Mutex<Watch>,
    wake: Condvar,
    watching: AtomicBool,
}

/// Two-way clipboard sync on the desktop's clipboard.
pub struct ClipboardSync {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ClipboardSync {
    /// Creates the sync on the clipboard of the running desktop; `transfer` supplies the
    /// staging folder. Without a usable clipboard every call fails softly.
    pub fn new(transfer: PlatformTransfer) -> Self {
        let opened = backend::open(&polter_desktop::detect());
        let (backend, problem) = match opened {
            Ok(b) => (Some(b), None),
            Err(why) => (None, Some(why)),
        };
        Self::with_parts(transfer, backend, problem)
    }

    fn with_parts(
        transfer: PlatformTransfer,
        backend: Option<Arc<dyn ClipboardBackend>>,
        problem: Option<String>,
    ) -> Self {
        let inner = Arc::new(Inner {
            transfer,
            backend,
            problem,
            downloads: DownloadRegistry::default(),
            announce_change: Mutex::new(None),
            watch: Mutex::new(Watch::default()),
            wake: Condvar::new(),
            watching: AtomicBool::new(false),
        });
        if let Some(backend) = &inner.backend {
            let weak = Arc::downgrade(&inner);
            backend.set_listener(Some(Arc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    lock(&inner.watch).changed = true;
                    inner.wake.notify_all();
                }
            })));
        }
        Self { inner }
    }

    /// Why the clipboard cannot be used, when it cannot.
    pub fn problem(&self) -> Option<&str> {
        self.inner.problem.as_deref()
    }

    /// Sets the handler that receives clipboard event JSON.
    pub fn set_on_clipboard_event(&self, callback: Option<ClipboardCallback>) {
        *lock(&self.inner.announce_change) = callback;
    }

    /// The download tokens, shareable with the HTTP threads.
    pub fn downloads(&self) -> DownloadRegistry {
        self.inner.downloads.clone()
    }

    /// Looks up a download token.
    pub fn download(&self, token: &str) -> Option<OutboundFile> {
        self.inner.downloads.get(token)
    }

    /// Starts or stops announcing clipboard changes made by other programs.
    pub fn set_watching(&self, active: bool) {
        if active {
            self.inner.transfer.sweep_clipboard_files();
            if self.inner.watching.swap(true, Ordering::SeqCst) {
                return;
            }
            let mut watch = lock(&self.inner.watch);
            watch.changed = false;
            watch.stop = false;
            if !watch.running {
                watch.running = true;
                let inner = self.inner.clone();
                let started = std::thread::Builder::new()
                    .name("clipboard-watch".into())
                    .spawn(move || inner.watch_loop());
                if started.is_err() {
                    watch.running = false;
                }
            }
        } else if self.inner.watching.swap(false, Ordering::SeqCst) {
            lock(&self.inner.watch).stop = true;
            self.inner.wake.notify_all();
        }
    }

    /// Whether changes are being announced.
    pub fn is_watching(&self) -> bool {
        self.inner.watching.load(Ordering::SeqCst)
    }

    /// Plain text on the clipboard, or empty when absent or over 2 MB.
    pub fn clipboard_text(&self) -> String {
        self.inner.text().unwrap_or_default()
    }

    /// Replaces the clipboard with plain text.
    pub fn put_text(&self, text: &str) -> Result<(), TransferError> {
        self.set_clipboard_content(Some(text), None)
    }

    /// Replaces the clipboard with HTML and/or text (2 MB limit each and combined, else 413).
    /// The write does not produce a change event.
    pub fn set_clipboard_content(
        &self,
        text: Option<&str>,
        html: Option<&str>,
    ) -> Result<(), TransferError> {
        let plain_bytes = text.map_or(0, str::len);
        let markup_bytes = html.map_or(0, str::len);
        if plain_bytes > CLIPBOARD_TEXT_LIMIT
            || markup_bytes > CLIPBOARD_TEXT_LIMIT
            || plain_bytes + markup_bytes > CLIPBOARD_TEXT_LIMIT
        {
            return Err(TransferError::new(
                "Clipboard content is larger than 2 MB.",
                413,
            ));
        }
        let mut offer: Offer = Vec::new();
        if let Some(h) = html.filter(|h| !h.is_empty()) {
            offer.push((HTML.to_string(), Arc::new(h.as_bytes().to_vec())));
        }
        match text {
            Some(t) if !t.is_empty() || html.is_none_or(str::is_empty) => {
                let bytes = Arc::new(t.as_bytes().to_vec());
                for name in TEXT_OFFER {
                    offer.push((name.to_string(), bytes.clone()));
                }
            }
            _ => {}
        }
        self.inner.write(offer)
    }

    /// Puts resolved staged files on the clipboard as a file list (and their paths as text);
    /// a single image file is also offered as image data so chat and design apps paste it.
    pub fn write_clipboard_files(&self, items: &[PastedFile]) {
        if items.is_empty() {
            return;
        }
        let _ = self.inner.write(file_offer(items));
    }

    /// Resolves staged file names and puts them on the clipboard.
    pub fn set_clipboard_files(&self, filenames: &[String]) -> Result<(), TransferError> {
        let items = self.inner.transfer.pasted_files(filenames)?;
        self.inner.write(file_offer(&items))
    }

    /// Checks for a change reported since the last check and emits at most one event.
    pub fn check_pasteboard(&self) {
        let changed = std::mem::take(&mut lock(&self.inner.watch).changed);
        if changed {
            self.inner.announce();
        }
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        if let Some(backend) = &self.inner.backend {
            backend.set_listener(None);
        }
        lock(&self.inner.watch).stop = true;
        self.inner.wake.notify_all();
    }
}

fn image_type(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

fn file_offer(items: &[PastedFile]) -> Offer {
    let paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
    let mut offer: Offer = vec![
        (
            URI_LIST.to_string(),
            Arc::new(files::uri_list(&paths).into_bytes()),
        ),
        (
            GNOME_FILES.to_string(),
            Arc::new(files::gnome_files(&paths).into_bytes()),
        ),
    ];
    if let [single] = items {
        if single.is_plain_file {
            let small = std::fs::metadata(&single.path).is_ok_and(|m| m.len() <= IMAGE_OFFER_LIMIT);
            if let (Some(kind), true) = (image_type(&single.path), small) {
                if let Ok(bytes) = std::fs::read(&single.path) {
                    offer.insert(0, (kind.to_string(), Arc::new(bytes)));
                }
            }
        }
    }
    let text: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let text = Arc::new(text.join("\n").into_bytes());
    for name in TEXT_OFFER {
        offer.push((name.to_string(), text.clone()));
    }
    offer
}

impl Inner {
    fn write(&self, offer: Offer) -> Result<(), TransferError> {
        let Some(backend) = &self.backend else {
            return Err(TransferError::new(
                self.problem
                    .clone()
                    .unwrap_or_else(|| "No clipboard.".into()),
                503,
            ));
        };
        backend
            .write(offer)
            .map_err(|why| TransferError::new(why, 500))
    }

    /// Plain text on the clipboard: `Ok(None)` without text, `Err(())` when it is over 2 MB or
    /// cannot be read.
    fn read_text(
        &self,
        backend: &dyn ClipboardBackend,
        types: &[String],
    ) -> Result<Option<String>, ()> {
        for name in TEXT_TYPES {
            if !types.iter().any(|t| t == name) {
                continue;
            }
            match backend.read(name, CLIPBOARD_TEXT_LIMIT) {
                Ok(Some(bytes)) if name == "STRING" => {
                    return Ok(Some(bytes.iter().map(|&b| char::from(b)).collect()));
                }
                Ok(Some(bytes)) => return Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
                Ok(None) => continue,
                Err(_) => return Err(()),
            }
        }
        Ok(None)
    }

    fn text(&self) -> Option<String> {
        let backend = self.backend.as_deref()?;
        let types = backend.types().ok()?;
        self.read_text(backend, &types).ok().flatten()
    }

    fn watch_loop(self: Arc<Self>) {
        loop {
            {
                let mut watch = lock(&self.watch);
                while !watch.changed && !watch.stop {
                    watch = self.wake.wait(watch).unwrap_or_else(|e| e.into_inner());
                }
                if watch.stop {
                    watch.running = false;
                    return;
                }
                watch.changed = false;
            }
            self.announce();
        }
    }

    fn announce(&self) {
        let Some(event) = self.detect_change() else {
            return;
        };
        let json = event.to_json();
        if let Some(callback) = lock(&self.announce_change).as_ref() {
            callback(&json);
        }
    }

    /// Reads the new clipboard and describes it, like the macOS pasteboard check.
    fn detect_change(&self) -> Option<ClipboardEvent> {
        let backend = self.backend.as_deref()?;
        let types = backend.types().ok()?;
        // A copied file first (file manager copy).
        for (name, parse) in [
            (URI_LIST, files::parse_uri_list as fn(&str) -> Vec<PathBuf>),
            (GNOME_FILES, files::parse_gnome_files),
        ] {
            if !types.iter().any(|t| t == name) {
                continue;
            }
            let Ok(Some(bytes)) = backend.read(name, FILE_LIST_LIMIT) else {
                continue;
            };
            let Some(path) = parse(&String::from_utf8_lossy(&bytes)).into_iter().next() else {
                continue;
            };
            let is_file = std::fs::metadata(&path).is_ok_and(|m| !m.is_dir());
            let size = std::fs::symlink_metadata(&path).map_or(0, |m| m.len() as i64);
            if is_file && size > 0 {
                let token = paths::new_uuid_string();
                let name = paths::file_url_last_path_component(&path.to_string_lossy());
                self.downloads.insert(
                    token.clone(),
                    OutboundFile {
                        path,
                        name: name.clone(),
                        size,
                    },
                );
                return Some(ClipboardEvent::File { name, size, token });
            }
            break;
        }
        let content: Vec<&String> = types
            .iter()
            .filter(|t| !META_TYPES.contains(&t.as_str()))
            .collect();
        let carries_media = content.iter().any(|t| t.starts_with("image/"));
        let markup_has_media = !carries_media
            && content.iter().any(|t| *t == HTML)
            && matches!(backend.read(HTML, CLIPBOARD_TEXT_LIMIT), Ok(Some(h))
                if markup_embeds_media(&String::from_utf8_lossy(&h)));
        // Text too large to send counts as text, and is not announced.
        let text = match self.read_text(backend, &types) {
            Ok(text) => text,
            Err(()) => return None,
        };
        let has_real_text = text.as_deref().is_some_and(|t| !t.is_empty());
        if carries_media || markup_has_media || (!content.is_empty() && !has_real_text) {
            return Some(ClipboardEvent::Rich);
        }
        match text {
            Some(t) if !t.is_empty() && t.len() <= CLIPBOARD_TEXT_LIMIT => {
                if t.len() <= MAX_INLINE_EVENT_TEXT_BYTES {
                    Some(ClipboardEvent::Text(t))
                } else {
                    Some(ClipboardEvent::TextFetch)
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "clipboard_tests.rs"]
mod tests;
