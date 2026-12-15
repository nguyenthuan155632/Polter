//! Pasteboard text, HTML and file read/write, change polling and download tokens.
//!
//! [`ClipboardSync`] owns AppKit objects and is not `Send`: create it and call it on one
//! thread (the main thread in the app, where its poll timer runs on the main run loop).
//! [`DownloadRegistry`] is the thread-safe half the download route reads.

use crate::error::TransferError;
use crate::json::push_string;
use crate::paths::{self, MAX_CLIPBOARD_TEXT_BYTES};
use crate::upload::{PlatformTransfer, ResolvedClipboardFile};
use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{msg_send, AllocAnyThread, ClassType};
use objc2_app_kit::{
    NSImage, NSPasteboard, NSPasteboardType, NSPasteboardTypeHTML, NSPasteboardTypePDF,
    NSPasteboardTypePNG, NSPasteboardTypeRTFD, NSPasteboardTypeString, NSPasteboardTypeTIFF,
    NSPasteboardURLReadingFileURLsOnlyKey, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSTimer, NSURL};
use objc2_uniform_type_identifiers::{UTType, UTTypeImage};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

/// Text up to this many UTF-8 bytes is sent inline in `clipboard-text` events.
pub const MAX_INLINE_EVENT_TEXT_BYTES: usize = 64 * 1024;
/// Most download tokens kept (oldest dropped first).
pub const MAX_DOWNLOAD_TOKENS: usize = 8;
/// Pasteboard poll interval while watching, in seconds.
pub const POLL_INTERVAL_SECONDS: f64 = 0.5;

/// A host file offered to the viewer for download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadEntry {
    /// Absolute path of the file.
    pub path: PathBuf,
    /// File name shown to the viewer.
    pub name: String,
    /// Size in bytes when offered.
    pub size: i64,
}

#[derive(Default)]
struct DownloadsState {
    entries: HashMap<String, DownloadEntry>,
    order: VecDeque<String>,
}

/// Thread-safe token-to-file map behind `GET /api/files/download?token=`.
#[derive(Clone, Default)]
pub struct DownloadRegistry(Arc<Mutex<DownloadsState>>);

impl DownloadRegistry {
    /// Looks up a download token.
    pub fn get(&self, token: &str) -> Option<DownloadEntry> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.get(token).cloned()
    }

    /// Stores an entry under `token`, keeping at most 8 tokens in FIFO order.
    pub fn insert(&self, token: String, entry: DownloadEntry) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while state.order.len() >= MAX_DOWNLOAD_TOKENS {
            if let Some(oldest) = state.order.pop_front() {
                state.entries.remove(&oldest);
            }
        }
        state.entries.insert(token.clone(), entry);
        state.order.push_back(token);
    }
}

/// A pasteboard change reported to viewers over the data channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardEvent {
    /// A single file was copied; downloadable with `token`.
    File {
        /// File name.
        name: String,
        /// Size in bytes.
        size: i64,
        /// Download token.
        token: String,
    },
    /// Images, rich HTML with media, or other non-text content.
    Rich,
    /// Plain text up to 64 KiB, sent inline.
    Text(String),
    /// Plain text over 64 KiB; the viewer fetches it with `GET /api/clipboard`.
    TextFetch,
}

impl ClipboardEvent {
    /// The JSON message sent to viewers.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"type\":");
        match self {
            ClipboardEvent::File { name, size, token } => {
                push_string(&mut out, "clipboard-file");
                out.push_str(",\"name\":");
                push_string(&mut out, name);
                out.push_str(&format!(",\"size\":{size},\"token\":"));
                push_string(&mut out, token);
            }
            ClipboardEvent::Rich => push_string(&mut out, "clipboard-rich"),
            ClipboardEvent::Text(text) => {
                push_string(&mut out, "clipboard-text");
                out.push_str(",\"text\":");
                push_string(&mut out, text);
            }
            ClipboardEvent::TextFetch => {
                push_string(&mut out, "clipboard-text");
                out.push_str(",\"fetch\":true");
            }
        }
        out.push('}');
        out
    }
}

/// Whether `html` holds an `<img`, `<svg`, `<picture`, `<canvas`, `<video` or `<object` tag
/// or a `data:image/` URL (case-insensitive).
pub fn html_contains_media(html: &str) -> bool {
    const TAGS: [&str; 6] = ["img", "svg", "picture", "canvas", "video", "object"];
    let lower = html.to_ascii_lowercase();
    if lower.contains("data:image/") {
        return true;
    }
    for (i, _) in lower.match_indices('<') {
        let rest = &lower[i + 1..];
        for tag in TAGS {
            if let Some(after) = rest.strip_prefix(tag) {
                let boundary = match after.chars().next() {
                    None => true,
                    Some(c) => !(c.is_alphanumeric() || c == '_'),
                };
                if boundary {
                    return true;
                }
            }
        }
    }
    false
}

/// Called with each clipboard event's JSON.
pub type ClipboardCallback = Box<dyn Fn(&str)>;

struct Inner {
    transfer: PlatformTransfer,
    pasteboard: RefCell<Retained<NSPasteboard>>,
    last_change_count: Cell<isize>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    downloads: DownloadRegistry,
    on_clipboard_event: RefCell<Option<ClipboardCallback>>,
}

/// Two-way clipboard sync on one pasteboard (the general one unless replaced).
pub struct ClipboardSync {
    inner: Rc<Inner>,
}

fn pb_type(t: &'static NSPasteboardType) -> &'static NSPasteboardType {
    t
}

fn string_type() -> &'static NSPasteboardType {
    // SAFETY: AppKit's pasteboard type constants are immutable NSStrings valid for the process.
    pb_type(unsafe { NSPasteboardTypeString })
}

fn html_type() -> &'static NSPasteboardType {
    // SAFETY: see `string_type`.
    pb_type(unsafe { NSPasteboardTypeHTML })
}

impl ClipboardSync {
    /// Creates the sync on the general pasteboard; `transfer` supplies the staging folder.
    pub fn new(transfer: PlatformTransfer) -> Self {
        Self::with_pasteboard(transfer, NSPasteboard::generalPasteboard())
    }

    /// Creates the sync on a given pasteboard (e.g. a private one in tests).
    pub fn with_pasteboard(transfer: PlatformTransfer, pb: Retained<NSPasteboard>) -> Self {
        let count = pb.changeCount();
        Self {
            inner: Rc::new(Inner {
                transfer,
                pasteboard: RefCell::new(pb),
                last_change_count: Cell::new(count),
                timer: RefCell::new(None),
                downloads: DownloadRegistry::default(),
                on_clipboard_event: RefCell::new(None),
            }),
        }
    }

    /// The pasteboard in use.
    pub fn pasteboard(&self) -> Retained<NSPasteboard> {
        self.inner.pasteboard.borrow().clone()
    }

    /// Replaces the pasteboard (e.g. a private one in tests) and adopts its change count.
    pub fn set_pasteboard(&self, pb: Retained<NSPasteboard>) {
        let count = pb.changeCount();
        *self.inner.pasteboard.borrow_mut() = pb;
        self.inner.last_change_count.set(count);
    }

    /// Sets the handler that receives clipboard event JSON.
    pub fn set_on_clipboard_event(&self, callback: Option<ClipboardCallback>) {
        *self.inner.on_clipboard_event.borrow_mut() = callback;
    }

    /// The download tokens, shareable with the HTTP threads.
    pub fn downloads(&self) -> DownloadRegistry {
        self.inner.downloads.clone()
    }

    /// Looks up a download token.
    pub fn download(&self, token: &str) -> Option<DownloadEntry> {
        self.inner.downloads.get(token)
    }

    /// Starts or stops polling the pasteboard every 0.5 s on the current run loop.
    pub fn set_watching(&self, active: bool) {
        if active {
            self.inner.transfer.prune_old_clipboard_files();
            if self.inner.timer.borrow().is_some() {
                return;
            }
            let count = self.inner.pasteboard.borrow().changeCount();
            self.inner.last_change_count.set(count);
            let weak: Weak<Inner> = Rc::downgrade(&self.inner);
            let block = RcBlock::new(move |_timer: std::ptr::NonNull<NSTimer>| {
                if let Some(inner) = weak.upgrade() {
                    inner.poll_pasteboard();
                }
            });
            // SAFETY: a scheduled timer fires on the run loop of the thread that scheduled it,
            // which is the only thread that uses this `ClipboardSync`; the block never crosses
            // threads.
            let timer = unsafe {
                NSTimer::scheduledTimerWithTimeInterval_repeats_block(
                    POLL_INTERVAL_SECONDS,
                    true,
                    &block,
                )
            };
            *self.inner.timer.borrow_mut() = Some(timer);
        } else if let Some(timer) = self.inner.timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    /// Whether the poll timer is running.
    pub fn is_watching(&self) -> bool {
        self.inner.timer.borrow().is_some()
    }

    /// Plain text on the pasteboard, or empty when absent or over 2 MB.
    pub fn clipboard_text(&self) -> String {
        autoreleasepool(|_| {
            let pb = self.inner.pasteboard.borrow();
            match pb.stringForType(string_type()) {
                Some(s) => {
                    let text = s.to_string();
                    if text.len() <= MAX_CLIPBOARD_TEXT_BYTES {
                        text
                    } else {
                        String::new()
                    }
                }
                None => String::new(),
            }
        })
    }

    /// Replaces the pasteboard with plain text.
    pub fn set_clipboard_text(&self, text: &str) -> Result<(), TransferError> {
        self.set_clipboard_content(Some(text), None)
    }

    /// Replaces the pasteboard with HTML and/or text (2 MB limit each and combined, else 413).
    /// The write does not produce a change event.
    pub fn set_clipboard_content(
        &self,
        text: Option<&str>,
        html: Option<&str>,
    ) -> Result<(), TransferError> {
        let text_bytes = text.map_or(0, str::len);
        let html_bytes = html.map_or(0, str::len);
        if text_bytes > MAX_CLIPBOARD_TEXT_BYTES
            || html_bytes > MAX_CLIPBOARD_TEXT_BYTES
            || text_bytes + html_bytes > MAX_CLIPBOARD_TEXT_BYTES
        {
            return Err(TransferError::new(
                "Clipboard content exceeds 2 MB limit.",
                413,
            ));
        }
        autoreleasepool(|_| {
            let pb = self.inner.pasteboard.borrow();
            pb.clearContents();
            if let Some(h) = html {
                if !h.is_empty() {
                    pb.setString_forType(&NSString::from_str(h), html_type());
                }
            }
            match text {
                Some(t) if !t.is_empty() => {
                    pb.setString_forType(&NSString::from_str(t), string_type());
                }
                Some(t) if html.is_none_or(str::is_empty) => {
                    pb.setString_forType(&NSString::from_str(t), string_type());
                }
                _ => {}
            }
            self.inner.last_change_count.set(pb.changeCount());
        });
        Ok(())
    }

    /// Puts resolved staged files on the pasteboard as file URLs; a single image file is
    /// also written as an image so chat and design apps paste it inline.
    pub fn write_clipboard_files(&self, items: &[ResolvedClipboardFile]) {
        if items.is_empty() {
            return;
        }
        autoreleasepool(|_| {
            let pb = self.inner.pasteboard.borrow();
            pb.clearContents();
            let urls: Vec<Retained<NSURL>> = items
                .iter()
                .map(|i| NSURL::fileURLWithPath(&NSString::from_str(&i.path.to_string_lossy())))
                .collect();
            let single_image = if items.len() == 1 && items[0].is_regular_file {
                let path = &items[0].path;
                let ext = match (path.parent(), path.file_name()) {
                    (Some(dir), Some(name)) => {
                        paths::file_url_path_extension(dir, &name.to_string_lossy())
                    }
                    _ => String::new(),
                };
                if ["png", "jpg", "jpeg", "webp", "gif"].contains(&ext.to_lowercase().as_str()) {
                    NSImage::initWithContentsOfURL(NSImage::alloc(), &urls[0])
                } else {
                    None
                }
            } else {
                None
            };
            let mut writers: Vec<&ProtocolObject<dyn NSPasteboardWriting>> = Vec::new();
            if let Some(image) = single_image.as_deref() {
                writers.push(ProtocolObject::from_ref(image));
                writers.push(ProtocolObject::from_ref(&*urls[0]));
            } else {
                for url in &urls {
                    writers.push(ProtocolObject::from_ref(&**url));
                }
            }
            pb.writeObjects(&NSArray::from_slice(&writers));
            self.inner.last_change_count.set(pb.changeCount());
        });
    }

    /// Resolves staged file names and puts them on the pasteboard.
    pub fn set_clipboard_files(&self, filenames: &[String]) -> Result<(), TransferError> {
        let items = self.inner.transfer.resolve_clipboard_files(filenames)?;
        self.write_clipboard_files(&items);
        Ok(())
    }

    /// Checks the pasteboard for a change and emits at most one event.
    pub fn poll_pasteboard(&self) {
        self.inner.poll_pasteboard();
    }
}

impl Inner {
    fn emit(&self, event: &ClipboardEvent) {
        let json = event.to_json();
        if let Some(cb) = self.on_clipboard_event.borrow().as_ref() {
            cb(&json);
        }
    }

    fn poll_pasteboard(&self) {
        let event = autoreleasepool(|_| self.detect_change());
        if let Some(event) = event {
            self.emit(&event);
        }
    }

    fn detect_change(&self) -> Option<ClipboardEvent> {
        let pb = self.pasteboard.borrow().clone();
        let current = pb.changeCount();
        if current == self.last_change_count.get() {
            return None;
        }
        self.last_change_count.set(current);

        // A copied file URL first (Finder copy).
        if let Some(path) = first_file_url_path(&pb) {
            let is_file = std::fs::metadata(&path).is_ok_and(|m| !m.is_dir());
            let size = std::fs::symlink_metadata(&path).map_or(0, |m| m.len() as i64);
            if is_file && size > 0 {
                let token = paths::new_uuid_string();
                let name = paths::file_url_last_path_component(&path);
                let entry = DownloadEntry {
                    path: PathBuf::from(&path),
                    name: name.clone(),
                    size,
                };
                self.downloads.insert(token.clone(), entry);
                return Some(ClipboardEvent::File { name, size, token });
            }
        }

        // Keep images, rich HTML with media and non-text clipboards as rich.
        let types: Vec<String> = pb
            .types()
            .map(|a| a.iter().map(|t| t.to_string()).collect())
            .unwrap_or_default();
        // SAFETY: AppKit's pasteboard type constants are immutable NSStrings.
        let rich_types = unsafe {
            [
                NSPasteboardTypePNG.to_string(),
                NSPasteboardTypeTIFF.to_string(),
                NSPasteboardTypePDF.to_string(),
                NSPasteboardTypeRTFD.to_string(),
            ]
        };
        let has_image_or_attachment = types
            .iter()
            .any(|t| rich_types.contains(t) || conforms_to_image(t));
        let html_has_media = !has_image_or_attachment
            && pb
                .stringForType(html_type())
                .is_some_and(|h| html_contains_media(&h.to_string()));
        let text = pb.stringForType(string_type()).map(|s| s.to_string());
        let has_non_empty_text = text.as_deref().is_some_and(|t| !t.is_empty());
        if has_image_or_attachment || html_has_media || (!types.is_empty() && !has_non_empty_text) {
            return Some(ClipboardEvent::Rich);
        }

        match text {
            Some(t) if !t.is_empty() && t.len() <= MAX_CLIPBOARD_TEXT_BYTES => {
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

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        if let Some(timer) = self.inner.timer.borrow_mut().take() {
            timer.invalidate();
        }
    }
}

fn conforms_to_image(type_id: &str) -> bool {
    match UTType::typeWithIdentifier(&NSString::from_str(type_id)) {
        // SAFETY: UTTypeImage is an immutable framework constant.
        Some(t) => t.conformsToType(unsafe { UTTypeImage }),
        None => false,
    }
}

fn first_file_url_path(pb: &NSPasteboard) -> Option<String> {
    let classes = NSArray::from_slice(&[NSURL::class()]);
    let yes = NSNumber::new_bool(true);
    // SAFETY: the key is an immutable AppKit constant.
    let key: &NSString = unsafe { NSPasteboardURLReadingFileURLsOnlyKey };
    let value: &AnyObject = &yes;
    let options = NSDictionary::from_slices(&[key], &[value]);
    // SAFETY: the class array holds NSURL and the options dictionary maps a reading option
    // key to an NSNumber, as the method expects.
    let objects = unsafe { pb.readObjectsForClasses_options(&classes, Some(&options)) }?;
    let first = objects.firstObject()?;
    let url = first.downcast_ref::<NSURL>()?;
    url.path().map(|p| p.to_string())
}

/// Creates a uniquely named private pasteboard (never the general one).
pub fn unique_pasteboard() -> Retained<NSPasteboard> {
    NSPasteboard::pasteboardWithUniqueName()
}

/// Releases a pasteboard created with [`unique_pasteboard`].
pub fn release_pasteboard(pb: &NSPasteboard) {
    // SAFETY: `releaseGlobally` takes no arguments and returns nothing.
    unsafe {
        let _: () = msg_send![pb, releaseGlobally];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSData;
    use std::cell::RefCell as StdRefCell;

    struct Fixture {
        sync: ClipboardSync,
        pb: Retained<NSPasteboard>,
        events: Rc<StdRefCell<Vec<String>>>,
        dir: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            release_pasteboard(&self.pb);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture() -> Fixture {
        let dir = paths::temporary_directory()
            .join(format!("polter-clip-test-{}", paths::new_uuid_string()));
        let transfer = PlatformTransfer::with_clipboard_dir(dir.clone());
        let pb = unique_pasteboard();
        let sync = ClipboardSync::with_pasteboard(transfer, pb.clone());
        let events = Rc::new(StdRefCell::new(Vec::new()));
        let e = events.clone();
        sync.set_on_clipboard_event(Some(Box::new(move |json| {
            e.borrow_mut().push(json.to_string())
        })));
        Fixture {
            sync,
            pb,
            events,
            dir,
        }
    }

    // Port of testPollEmitsClipboardRichForImagePasteboard.
    #[test]
    fn poll_emits_clipboard_rich_for_image_pasteboard() {
        let f = fixture();
        f.pb.clearContents();
        let png = NSData::with_bytes(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        // SAFETY: immutable AppKit constant.
        assert!(f
            .pb
            .setData_forType(Some(&png), unsafe { NSPasteboardTypePNG }));
        f.sync.poll_pasteboard();
        assert_eq!(*f.events.borrow(), vec!["{\"type\":\"clipboard-rich\"}"]);
    }

    // Port of testPollEmitsClipboardRichForHtmlWithImageAndFallbackText.
    #[test]
    fn poll_emits_clipboard_rich_for_html_with_image_and_fallback_text() {
        let f = fixture();
        f.pb.clearContents();
        let html = "hello<b>rich</b><img src=\"data:image/png;base64,iVBORw0KGgo=\">";
        assert!(f
            .pb
            .setString_forType(&NSString::from_str(html), html_type()));
        assert!(f
            .pb
            .setString_forType(&NSString::from_str("hellorich"), string_type()));
        f.sync.poll_pasteboard();
        let events = f.events.borrow();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0], "{\"type\":\"clipboard-rich\"}");
        assert!(!events[0].contains("\"text\""));
    }

    // Port of testPollEmitsClipboardTextForPlainHtmlWithoutMedia.
    #[test]
    fn poll_emits_clipboard_text_for_plain_html_without_media() {
        let f = fixture();
        f.pb.clearContents();
        assert!(f
            .pb
            .setString_forType(&NSString::from_str("<b>hello</b>"), html_type()));
        assert!(f
            .pb
            .setString_forType(&NSString::from_str("hello"), string_type()));
        f.sync.poll_pasteboard();
        assert_eq!(
            *f.events.borrow(),
            vec!["{\"type\":\"clipboard-text\",\"text\":\"hello\"}"]
        );
    }

    // Port of testSetClipboardContentPreservesHtmlAndTextViaController (pasteboard half).
    #[test]
    fn set_clipboard_content_preserves_html_and_text_without_event() {
        let f = fixture();
        let html = "hello<b>rich</b><img src=\"data:image/png;base64,iVBORw0KGgo=\">";
        f.sync
            .set_clipboard_content(Some("hellorich"), Some(html))
            .unwrap();
        assert_eq!(
            f.pb.stringForType(html_type())
                .map(|s| s.to_string())
                .as_deref(),
            Some(html)
        );
        assert_eq!(f.sync.clipboard_text(), "hellorich");
        f.sync.poll_pasteboard();
        assert!(f.events.borrow().is_empty());
    }

    #[test]
    fn set_clipboard_content_limits_and_empty_text() {
        let f = fixture();
        let big = "x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1);
        let err = f.sync.set_clipboard_content(Some(&big), None).unwrap_err();
        assert_eq!(
            err,
            TransferError::new("Clipboard content exceeds 2 MB limit.", 413)
        );
        let half = "y".repeat(MAX_CLIPBOARD_TEXT_BYTES / 2 + 1);
        assert_eq!(
            f.sync
                .set_clipboard_content(Some(&half), Some(&half))
                .unwrap_err()
                .status,
            413
        );
        f.sync.set_clipboard_text("").unwrap();
        let types: Vec<String> =
            f.pb.types()
                .map(|a| a.iter().map(|t| t.to_string()).collect())
                .unwrap_or_default();
        assert!(types.contains(&string_type().to_string()));
        f.sync
            .set_clipboard_content(Some(""), Some("<i>x</i>"))
            .unwrap();
        assert_eq!(f.sync.clipboard_text(), "");
        assert!(f.pb.stringForType(html_type()).is_some());
    }

    #[test]
    fn poll_reports_large_text_for_fetch_and_ignores_unchanged() {
        let f = fixture();
        f.pb.clearContents();
        let text = "z".repeat(MAX_INLINE_EVENT_TEXT_BYTES + 1);
        f.pb.setString_forType(&NSString::from_str(&text), string_type());
        f.sync.poll_pasteboard();
        f.sync.poll_pasteboard();
        assert_eq!(
            *f.events.borrow(),
            vec!["{\"type\":\"clipboard-text\",\"fetch\":true}"]
        );
        assert_eq!(f.sync.clipboard_text(), text);
    }

    #[test]
    fn poll_reports_copied_file_with_download_token() {
        let f = fixture();
        std::fs::create_dir_all(&f.dir).unwrap();
        let file = f.dir.join("report.txt");
        std::fs::write(&file, b"12345").unwrap();
        f.pb.clearContents();
        let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
        f.pb.writeObjects(&NSArray::from_slice(&[
            ProtocolObject::from_ref(&*url) as &ProtocolObject<dyn NSPasteboardWriting>
        ]));
        f.sync.poll_pasteboard();
        let events = f.events.borrow();
        assert_eq!(events.len(), 1);
        assert!(events[0].starts_with(
            "{\"type\":\"clipboard-file\",\"name\":\"report.txt\",\"size\":5,\"token\":\""
        ));
        let token = &events[0][events[0].len() - 38..events[0].len() - 2];
        let entry = f.sync.download(token).unwrap();
        assert_eq!(entry.name, "report.txt");
        assert_eq!(entry.size, 5);
        assert_eq!(f.sync.downloads().get(token), Some(entry));
    }

    #[test]
    fn set_clipboard_files_writes_urls_and_inline_image() {
        let f = fixture();
        std::fs::create_dir_all(f.dir.join("t")).unwrap();
        std::fs::write(f.dir.join("t/a.txt"), b"a").unwrap();
        std::fs::write(f.dir.join("t/b.txt"), b"b").unwrap();
        f.sync
            .set_clipboard_files(&["t/a.txt".into(), "t/b.txt".into(), "../x".into()])
            .unwrap();
        let classes = NSArray::from_slice(&[NSURL::class()]);
        // SAFETY: class array of NSURL, no options.
        let objs = unsafe { f.pb.readObjectsForClasses_options(&classes, None) }.unwrap();
        let names: Vec<String> = objs
            .iter()
            .filter_map(|o| {
                o.downcast_ref::<NSURL>()
                    .and_then(|u| u.lastPathComponent())
            })
            .map(|s| s.to_string())
            .collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        f.sync.poll_pasteboard();
        assert!(f.events.borrow().is_empty());

        // A single image that does not decode is written as a plain file URL.
        std::fs::write(f.dir.join("t/broken.png"), b"not a png").unwrap();
        f.sync
            .set_clipboard_files(&["t/broken.png".into()])
            .unwrap();
        // SAFETY: immutable AppKit constant.
        let png = f.pb.dataForType(unsafe { NSPasteboardTypePNG });
        assert!(png.is_none());

        assert_eq!(
            f.sync.set_clipboard_files(&["missing".into()]).unwrap_err(),
            TransferError::new("No valid clipboard files.", 400)
        );
    }

    #[test]
    fn html_media_detection() {
        assert!(html_contains_media("<IMG src=x>"));
        assert!(html_contains_media("<svg>"));
        assert!(html_contains_media("<picture"));
        assert!(html_contains_media("x<canvas id=1>"));
        assert!(html_contains_media("<video/>"));
        assert!(html_contains_media("<object data=x>"));
        assert!(html_contains_media("url(DATA:IMAGE/png;base64,)"));
        assert!(!html_contains_media("<b>hello</b>"));
        assert!(!html_contains_media("<imgx>"));
        assert!(!html_contains_media("<image>"));
        assert!(!html_contains_media("< img>"));
        assert!(!html_contains_media("<svg_x>"));
        assert!(html_contains_media("<svg-x>"));
    }

    #[test]
    fn download_registry_keeps_eight_newest() {
        let reg = DownloadRegistry::default();
        for i in 0..10 {
            reg.insert(
                format!("t{i}"),
                DownloadEntry {
                    path: PathBuf::from("/tmp/x"),
                    name: format!("n{i}"),
                    size: i,
                },
            );
        }
        assert!(reg.get("t0").is_none());
        assert!(reg.get("t1").is_none());
        assert_eq!(reg.get("t2").unwrap().name, "n2");
        assert_eq!(reg.get("t9").unwrap().size, 9);
    }

    #[test]
    fn event_json() {
        assert_eq!(
            ClipboardEvent::File {
                name: "a/b \"c\".txt".into(),
                size: 12,
                token: "T".into()
            }
            .to_json(),
            "{\"type\":\"clipboard-file\",\"name\":\"a\\/b \\\"c\\\".txt\",\"size\":12,\"token\":\"T\"}"
        );
        assert_eq!(
            ClipboardEvent::Text("l1\nl2".into()).to_json(),
            "{\"type\":\"clipboard-text\",\"text\":\"l1\\nl2\"}"
        );
    }
}
