//! The Windows clipboard behind the shared [`ClipboardBackend`] seam: plain text, `CF_HTML`
//! and `CF_HDROP` file lists of `polter-win-system`, under the MIME type names the shared sync
//! asks for. A picture shows up as an `image/bmp` type so the sync reports rich content; it is
//! never read or written here.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use polter_win_system::clipboard::{Clipboard, Contents};

use crate::linux::backend::{ClipboardBackend, Listener, Offer, ReadError};
use crate::linux::files;

const TEXT: &str = "text/plain;charset=utf-8";
const HTML: &str = "text/html";
const URI_LIST: &str = "text/uri-list";
const IMAGE: &str = "image/bmp";

pub(crate) struct WinClipboard {
    clipboard: Clipboard,
    listener: Arc<Mutex<Option<Listener>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl WinClipboard {
    pub(crate) fn open() -> Result<WinClipboard, String> {
        let listener: Arc<Mutex<Option<Listener>>> = Arc::new(Mutex::new(None));
        let notify = listener.clone();
        let clipboard = Clipboard::new(Some(Box::new(move |_sequence| {
            let current = lock(&notify).clone();
            if let Some(listener) = current {
                listener();
            }
        })))
        .map_err(|e| e.to_string())?;
        Ok(WinClipboard {
            clipboard,
            listener,
        })
    }

    fn contents(&self) -> Result<Contents, String> {
        self.clipboard.contents().map_err(|e| e.to_string())
    }
}

/// The type names for clipboard contents, most specific first.
pub(crate) fn type_names(contents: &Contents) -> Vec<String> {
    let mut names = Vec::new();
    if !contents.files.is_empty() {
        names.push(URI_LIST.to_string());
    }
    if contents.image {
        names.push(IMAGE.to_string());
    }
    if contents.html.is_some() {
        names.push(HTML.to_string());
    }
    if contents.text.is_some() {
        names.push(TEXT.to_string());
    }
    names
}

/// The bytes of one type of clipboard contents.
pub(crate) fn bytes_of(contents: Contents, type_name: &str) -> Option<Vec<u8>> {
    match type_name {
        TEXT => contents.text.map(String::into_bytes),
        HTML => contents.html.map(String::into_bytes),
        URI_LIST if !contents.files.is_empty() => {
            Some(files::uri_list(&contents.files).into_bytes())
        }
        _ => None,
    }
}

impl ClipboardBackend for WinClipboard {
    fn types(&self) -> Result<Vec<String>, String> {
        Ok(type_names(&self.contents()?))
    }

    fn read(&self, type_name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError> {
        let contents = self.contents().map_err(ReadError::Failed)?;
        match bytes_of(contents, type_name) {
            Some(bytes) if bytes.len() > limit => Err(ReadError::TooLarge),
            other => Ok(other),
        }
    }

    fn write(&self, offer: Offer) -> Result<(), String> {
        let find = |name: &str| {
            offer
                .iter()
                .find(|(t, _)| t == name)
                .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        };
        if let Some(list) = find(URI_LIST) {
            let paths: Vec<PathBuf> = files::parse_uri_list(&list);
            if !paths.is_empty() {
                return self.clipboard.set_files(&paths).map_err(|e| e.to_string());
            }
        }
        let text = find(TEXT)
            .or_else(|| find("text/plain"))
            .or_else(|| find("UTF8_STRING"));
        let html = find(HTML);
        if text.is_none() && html.is_none() {
            return Err("Only text, HTML and files can be put on the Windows clipboard.".into());
        }
        self.clipboard
            .set_content(html.as_deref(), text.as_deref())
            .map_err(|e| e.to_string())
    }

    fn set_listener(&self, listener: Option<Listener>) {
        *lock(&self.listener) = listener;
    }
}
