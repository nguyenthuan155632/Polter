//! Input on GNOME and KDE (Wayland) through the RemoteDesktop portal session that the screen
//! capture shares, so one approval at the computer covers both.

use std::sync::Arc;
use std::time::Instant;

use polter_desktop::Output;
use polter_portal::{Axis, Session};

use super::backend::{Button, FingerScroll, Injector, Scroll};

/// Pixels of a smooth scroll per wheel notch (as in the other injectors).
const PIXELS_PER_NOTCH: f64 = 48.0;

/// Axis units the compositor counts as one wheel notch: mutter counts portal axis values in
/// notches (it multiplies them by 10 into Wayland axis units), KWin takes Wayland's 15.
fn units_per_notch() -> f64 {
    let gnome = std::env::var("XDG_CURRENT_DESKTOP")
        .map(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("gnome")))
        .unwrap_or(false);
    if gnome {
        1.0
    } else {
        15.0
    }
}

pub(crate) struct PortalInjector {
    session: Arc<Session>,
    held_keys: Vec<u32>,
    held_buttons: Vec<u32>,
    units_per_notch: f64,
    finger: FingerScroll,
}

fn err(e: polter_portal::Error) -> String {
    e.to_string()
}

impl PortalInjector {
    /// Uses the shared portal session, opening it (and asking at the computer) when needed.
    pub(crate) fn open() -> Result<Self, String> {
        let session = polter_portal::shared().get().map_err(err)?;
        if !session.input_allowed() {
            return Err(polter_portal::Error::InputNotAllowed.to_string());
        }
        Ok(Self {
            session,
            held_keys: Vec::new(),
            held_buttons: Vec::new(),
            units_per_notch: units_per_notch(),
            finger: FingerScroll::default(),
        })
    }

    /// Fails once the session ended, so the caller opens a new injector (and session).
    fn live(&self) -> Result<&Session, String> {
        if self.session.is_closed() {
            Err(polter_portal::Error::SessionClosed.to_string())
        } else {
            Ok(&self.session)
        }
    }
}

fn button_code(button: Button) -> u32 {
    match button {
        Button::Left => 0x110,
        Button::Right => 0x111,
        Button::Middle => 0x112,
        Button::Back => 0x113,
        Button::Forward => 0x114,
    }
}

impl Injector for PortalInjector {
    fn move_pointer(
        &mut self,
        output: &Output,
        all: &[Output],
        x: f64,
        y: f64,
    ) -> Result<(), String> {
        let session = self.live()?;
        if let Some(monitor) = polter_portal::mutter::virtual_monitor(&output.name) {
            // A GNOME virtual display made by this host is not part of the portal session; its
            // own stream takes the pointer, in pixels.
            let scale = |pixels: u32, logical: u32| {
                if logical > 0 {
                    f64::from(pixels) / f64::from(logical)
                } else {
                    1.0
                }
            };
            let x = x * scale(output.pixel_width, output.width);
            let y = y * scale(output.pixel_height, output.height);
            return monitor.pointer_move(x, y).map_err(err);
        }
        let stream = polter_portal::stream_for_monitor(
            session.streams(),
            (output.x, output.y, output.width, output.height),
            all.len(),
        )
        .ok_or_else(|| {
            format!(
                "The screen {} was not shared at the computer, so the pointer cannot reach it.",
                output.name
            )
        })?;
        session.pointer_move(stream.id, x, y).map_err(err)
    }

    /// On the window's own RemoteDesktop session: mutter maps motion on a window stream into
    /// the window. Buttons and keys still go through the shared session, at the one pointer.
    fn move_in_window(&mut self, window: u32, x: f64, y: f64) -> Result<(), String> {
        self.live()?;
        let pick = polter_portal::window_picker()
            .get(window)
            .ok_or_else(|| polter_portal::Error::SessionClosed.to_string())?;
        pick.pointer_move(x, y).map_err(err)
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), String> {
        let code = button_code(button);
        self.live()?.pointer_button(code, down).map_err(err)?;
        if down {
            if !self.held_buttons.contains(&code) {
                self.held_buttons.push(code);
            }
        } else {
            self.held_buttons.retain(|&b| b != code);
        }
        Ok(())
    }

    fn scroll(&mut self, scroll: Scroll) -> Result<(), String> {
        let units = self.units_per_notch;
        match scroll {
            Scroll::Smooth { dx, dy } => {
                let scale = |v: f64| (v * units / PIXELS_PER_NOTCH).clamp(-1e4, 1e4);
                if dx != 0.0 || dy != 0.0 {
                    self.live()?.scroll(scale(dx), scale(dy)).map_err(err)?;
                    self.finger.note(dx, dy, Instant::now());
                }
                Ok(())
            }
            Scroll::Steps { dx, dy } => {
                // A wheel turn after finger scrolling begins a new scroll.
                self.scroll_stop()?;
                let session = self.live()?;
                if dy != 0 {
                    session
                        .scroll_discrete(Axis::Vertical, dy.clamp(-1000, 1000))
                        .map_err(err)?;
                }
                if dx != 0 {
                    session
                        .scroll_discrete(Axis::Horizontal, dx.clamp(-1000, 1000))
                        .map_err(err)?;
                }
                Ok(())
            }
        }
    }

    fn scroll_stop(&mut self) -> Result<(), String> {
        if self.finger.finish().is_none() {
            return Ok(());
        }
        self.live()?.scroll_stop().map_err(err)
    }

    fn key(&mut self, evdev: u32, down: bool) -> Result<(), String> {
        self.live()?.key(evdev, down).map_err(err)?;
        if down {
            if !self.held_keys.contains(&evdev) {
                self.held_keys.push(evdev);
            }
        } else {
            self.held_keys.retain(|&k| k != evdev);
        }
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        self.live()?.type_text(text).map_err(err)
    }

    fn release_all(&mut self) -> Result<(), String> {
        self.live()?;
        let session = Arc::clone(&self.session);
        let mut result = Ok(());
        for code in std::mem::take(&mut self.held_buttons) {
            if let Err(e) = session.pointer_button(code, false) {
                result = Err(err(e));
            }
        }
        for key in std::mem::take(&mut self.held_keys).into_iter().rev() {
            if let Err(e) = session.key(key, false) {
                result = Err(err(e));
            }
        }
        result
    }

    fn maintain(&mut self) -> Result<(), String> {
        self.live()?;
        if self.finger.quiet(Instant::now()) {
            self.scroll_stop()?;
        }
        Ok(())
    }
}

impl Drop for PortalInjector {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}
