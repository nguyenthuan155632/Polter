//! Single windows on GNOME and KDE Plasma (Wayland), picked at the computer.
//!
//! These desktops give an ordinary app no window list, so the viewer cannot choose a window.
//! What their screen sharing portal does allow: the user at the computer picks one window in
//! the desktop's own dialog, and the stream then shows only that window, its size following
//! the window (`polter_portal::window_picker`). So the list here is always empty; the viewer
//! asks for a pick instead (`POST /api/windows/pick`) and then shares the window it gets like
//! any other, without fitting or raising, which these desktops do not allow either.
//!
//! Input: on GNOME the window's own RemoteDesktop session moves the pointer on its stream,
//! and mutter maps that into the window wherever it is; buttons and keys go to the one
//! pointer and keyboard. KDE Plasma starts window streams only in sessions without input, so
//! there a picked window is view only.

use std::sync::{Arc, Weak};
use std::time::Duration;

use polter_portal::{window_picker, Error, WindowPicker};

use crate::window::{Rect, WindowInfo, WindowShares, WindowSystem};

/// How long a picked window nobody switched to keeps its session.
pub(crate) const UNUSED_PICK: Duration = Duration::from_secs(30);

/// The window system of a portal desktop that can share single windows; `None` where the
/// portal cannot.
pub(crate) fn connect() -> Option<Arc<dyn WindowSystem>> {
    window_picker()
        .offered()
        .then(|| Arc::new(PickedWindows) as Arc<dyn WindowSystem>)
}

/// Windows picked at the computer, by the numbers the picker gave them.
pub(crate) struct PickedWindows;

/// The display a picked window counts as being on: the main one (its place is unknown).
fn main_display() -> u32 {
    polter_platform::screen_display_ids()
        .first()
        .copied()
        .unwrap_or(0)
}

impl WindowSystem for PickedWindows {
    fn list(&self) -> Vec<WindowInfo> {
        Vec::new()
    }

    fn window(&self, id: u32) -> Option<WindowInfo> {
        let pick = window_picker().get(id)?;
        let (width, height) = pick.size();
        Some(WindowInfo {
            id,
            pid: 0,
            app: String::new(),
            title: String::new(),
            frame: Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
            display: main_display(),
            on_screen: true,
        })
    }

    fn visible_area(&self, _display: u32) -> Option<Rect> {
        None
    }

    fn display_bounds(&self, _display: u32) -> Option<Rect> {
        None
    }

    fn can_arrange(&self) -> bool {
        false
    }

    fn is_full_screen(&self, _window: &WindowInfo) -> bool {
        false
    }

    fn set_frame(&self, _window: &WindowInfo, _frame: Rect) -> Option<Rect> {
        None
    }

    fn front_window(&self) -> Option<(u32, i32, Rect)> {
        None
    }

    fn raise(&self, _window: &WindowInfo) -> bool {
        false
    }

    fn picked(&self, id: u32) -> Option<bool> {
        if !WindowPicker::is_pick(id) {
            return None;
        }
        Some(window_picker().get(id).is_some_and(|p| p.controllable()))
    }

    fn picks_at_computer(&self) -> bool {
        true
    }
}

/// A window the user at the computer picked: its number, and whether input can reach it.
pub(crate) struct Picked {
    pub id: u32,
    pub controllable: bool,
}

/// Shows the desktop's dialog and waits for the user at the computer to pick a window (or
/// refuse). The window's session closes again once nobody shares it ([`release_later`]),
/// also when nobody switches to it within [`UNUSED_PICK`].
pub(crate) fn pick(shares: &Arc<WindowShares>) -> Result<Picked, Error> {
    let pick = window_picker().pick(|_| true)?;
    release_later(pick.id, Arc::downgrade(shares), UNUSED_PICK);
    Ok(Picked {
        id: pick.id,
        controllable: pick.controllable(),
    })
}

/// Closes picked window `id`'s session `after` from now unless a session shares it then.
/// Other windows are left alone.
pub(crate) fn release_later(id: u32, shares: Weak<WindowShares>, after: Duration) {
    if !WindowPicker::is_pick(id) {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(after);
        let Some(shares) = shares.upgrade() else {
            return;
        };
        if !shares.is_shared(id) {
            window_picker().release(id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_windows_are_not_picked_and_an_unknown_pick_is_gone() {
        assert_eq!(PickedWindows.picked(0x0040_0001), None);
        // A pick number with no live pick: view only, and no window.
        assert_eq!(PickedWindows.picked(0x7E00_0FFF), Some(false));
        assert!(PickedWindows.window(0x7E00_0FFF).is_none());
        assert!(PickedWindows.list().is_empty());
        assert!(PickedWindows.picks_at_computer());
    }
}
