//! The clipboard on GNOME and KDE (Wayland) through the portal session that screen capture
//! and input share. The clipboard is only reachable while that session is open (while a viewer
//! is connected); without one the clipboard reads as empty and writes fail.

use std::sync::{Arc, Mutex};

use polter_portal::{Event, Session};

use super::backend::{ClipboardBackend, Listener, Offer, ReadError};

pub(crate) struct PortalClipboard {
    listener: Arc<Mutex<Option<Listener>>>,
    event_listener: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn session() -> Result<Arc<Session>, String> {
    let session = polter_portal::shared().current().ok_or(
        "The clipboard is shared once a viewer is connected and screen sharing is approved.",
    )?;
    if !session.clipboard_available() {
        return Err(polter_portal::Error::ClipboardUnavailable.to_string());
    }
    Ok(session)
}

impl PortalClipboard {
    pub(crate) fn open() -> Result<Self, String> {
        let listener: Arc<Mutex<Option<Listener>>> = Arc::default();
        let target = Arc::clone(&listener);
        let event_listener = polter_portal::shared().add_event_listener(move |event| {
            // Own writes (also the pastes that type text) are not changes to report.
            if let Event::ClipboardChanged { ours: false, .. } = event {
                if let Some(listener) = lock(&target).clone() {
                    listener();
                }
            }
        });
        Ok(Self {
            listener,
            event_listener,
        })
    }
}

impl ClipboardBackend for PortalClipboard {
    fn types(&self) -> Result<Vec<String>, String> {
        match polter_portal::shared().current() {
            Some(session) if session.clipboard_available() => Ok(session.clipboard_mime_types()),
            _ => Ok(Vec::new()),
        }
    }

    fn read(&self, type_name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError> {
        let session = session().map_err(ReadError::Failed)?;
        if !session
            .clipboard_mime_types()
            .iter()
            .any(|t| t == type_name)
        {
            return Ok(None);
        }
        let data = session
            .read_clipboard(type_name)
            .map_err(|e| ReadError::Failed(e.to_string()))?;
        if data.len() > limit {
            return Err(ReadError::TooLarge);
        }
        Ok(Some(data))
    }

    fn write(&self, offer: Offer) -> Result<(), String> {
        let session = session()?;
        session
            .set_clipboard(
                offer
                    .into_iter()
                    .map(|(name, data)| (name, data.as_ref().clone()))
                    .collect(),
            )
            .map_err(|e| e.to_string())
    }

    fn set_listener(&self, listener: Option<Listener>) {
        *lock(&self.listener) = listener;
    }
}

impl Drop for PortalClipboard {
    fn drop(&mut self) {
        polter_portal::shared().remove_event_listener(self.event_listener);
    }
}
