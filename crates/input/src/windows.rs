//! `SendInput` behind the shared [`Injector`] seam, through `polter-win-system`. The session
//! speaks evdev codes (its key table is shared with Linux); they go back to DOM codes and from
//! there to PC scan codes. Input that Windows withholds (an elevated foreground window, a
//! secure desktop) is not an error of the injector: the events are dropped and the reason is
//! handed to the session, which reports it to the viewer.

use polter_desktop::Output;
use polter_win_system::input::{self as win, InjectError, Injector as SendInput};

use crate::linux::backend::{output_pixel, Button, Injector, Scroll};
use crate::linux::keys::EVDEV_KEYS;

/// Why the viewer's Ctrl+Alt+Del does nothing on this host.
pub(crate) const SECURE_ATTENTION_UNSUPPORTED: &str = "Ctrl+Alt+Del cannot be sent: Windows \
     accepts it only from a service, and this host runs as a normal program.";

/// Whether a data-channel message is the viewer's secure attention request
/// (`{"type":"sas"}`, sent for Ctrl+Alt+Del and Ctrl+Alt+End).
pub(crate) fn is_secure_attention(data: &[u8]) -> bool {
    data.trim_ascii() == br#"{"type":"sas"}"#
}

/// The process's `SendInput` injector.
pub(crate) struct WinInjector {
    inner: SendInput,
    blocked: Option<String>,
}

impl WinInjector {
    pub(crate) fn new() -> WinInjector {
        WinInjector {
            inner: SendInput::new(),
            blocked: None,
        }
    }

    /// Keeps a block reason and swallows it; other failures stay errors.
    fn settle(&mut self, result: Result<(), InjectError>) -> Result<(), String> {
        match result {
            Ok(()) => Ok(()),
            Err(InjectError::Blocked(why)) => {
                self.blocked = Some(why.to_string());
                Ok(())
            }
            Err(InjectError::Failed(why)) => Err(why),
        }
    }
}

/// The DOM code of an evdev code from the shared key table.
fn dom_code(evdev: u32) -> Option<&'static str> {
    EVDEV_KEYS
        .iter()
        .find(|&&(_, key)| key == evdev)
        .map(|&(name, _)| name)
}

fn win_button(button: Button) -> win::Button {
    match button {
        Button::Left => win::Button::Left,
        Button::Middle => win::Button::Middle,
        Button::Right => win::Button::Right,
        Button::Back => win::Button::Back,
        Button::Forward => win::Button::Forward,
    }
}

impl Injector for WinInjector {
    fn move_pointer(
        &mut self,
        output: &Output,
        _all: &[Output],
        x: f64,
        y: f64,
    ) -> Result<(), String> {
        let (px, py) = output_pixel(output, x, y);
        let result = self.inner.move_to_pixel(px, py);
        self.settle(result)
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), String> {
        let result = self.inner.button(win_button(button), down);
        self.settle(result)
    }

    fn scroll(&mut self, scroll: Scroll) -> Result<(), String> {
        let scroll = match scroll {
            Scroll::Smooth { dx, dy } => win::Scroll::Smooth { dx, dy },
            Scroll::Steps { dx, dy } => win::Scroll::Steps { dx, dy },
        };
        let result = self.inner.scroll(scroll);
        self.settle(result)
    }

    fn key(&mut self, evdev: u32, down: bool) -> Result<(), String> {
        let Some(code) = dom_code(evdev) else {
            return Ok(());
        };
        let result = self.inner.key(code, down).map(|_| ());
        self.settle(result)
    }

    fn text(&mut self, text: &str) -> Result<(), String> {
        let result = self.inner.text(text);
        self.settle(result)
    }

    fn release_all(&mut self) -> Result<(), String> {
        self.inner.release_all();
        Ok(())
    }

    fn take_blocked(&mut self) -> Option<String> {
        self.blocked.take()
    }
}
