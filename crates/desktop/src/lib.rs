//! Linux display server detection and the output list shared by capture, input and display rows.
//! Empty on other systems.
#![cfg(target_os = "linux")]
#![deny(unsafe_op_in_unsafe_fn)]

mod portal;
mod wayland;
mod x11;

/// Display server the host runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Desktop {
    /// An X11 session.
    X11,
    /// A Wayland compositor with the wlr screencopy protocol.
    Wlroots,
    /// A Wayland compositor without the wlr protocols whose session offers the
    /// xdg-desktop-portal RemoteDesktop and ScreenCast interfaces (GNOME, KDE Plasma).
    Portal,
    /// Anything else; the text tells the user why.
    Unsupported(String),
}

impl Desktop {
    /// Short name for logs and the status API.
    pub fn label(&self) -> &str {
        match self {
            Desktop::X11 => "X11",
            Desktop::Wlroots => "Wayland (wlroots)",
            Desktop::Portal => "Wayland (portal)",
            Desktop::Unsupported(_) => "unsupported",
        }
    }
}

/// One connected output, in the desktop's global coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// Identifier derived from the connector name, stable across restarts and never 0.
    pub id: u32,
    /// Connector name, for example `DP-1`.
    pub name: String,
    /// Left edge in logical coordinates.
    pub x: i32,
    /// Top edge in logical coordinates.
    pub y: i32,
    /// Logical width.
    pub width: u32,
    /// Logical height.
    pub height: u32,
    /// Width of the captured picture in pixels.
    pub pixel_width: u32,
    /// Height of the captured picture in pixels.
    pub pixel_height: u32,
    /// Refresh rate in millihertz, 0 when unknown.
    pub refresh_mhz: u32,
    /// Whether this is the primary output.
    pub primary: bool,
}

/// One display mode of an output, in pixels and in the output's unrotated orientation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputMode {
    /// Identifier to pass to [`set_mode`] (RandR mode id on X11, list index on Wayland).
    pub id: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in millihertz, 0 when unknown.
    pub refresh_mhz: u32,
    /// The output uses this mode now.
    pub current: bool,
    /// The monitor prefers this mode.
    pub preferred: bool,
}

/// The modes of one output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeList {
    /// Every mode the output offers (on wlroots often only the current one).
    pub modes: Vec<OutputMode>,
    /// The output is turned by 90 or 270 degrees, so the picture swaps width and height.
    pub quarter_turn: bool,
    /// Whether [`set_mode`] can switch modes on this desktop.
    pub can_switch: bool,
}

/// Lists the modes of output `id`.
pub fn mode_list(desktop: &Desktop, id: u32) -> Result<ModeList, String> {
    match desktop {
        Desktop::X11 => x11::mode_list(id),
        Desktop::Wlroots | Desktop::Portal => wayland::mode_list(id),
        Desktop::Unsupported(why) => Err(why.clone()),
    }
}

/// Switches output `id` to mode `mode_id` of its [`mode_list`]. Only X11 (RandR) can do this.
pub fn set_mode(desktop: &Desktop, id: u32, mode_id: u32) -> Result<(), String> {
    match desktop {
        Desktop::X11 => x11::set_mode(id, mode_id),
        Desktop::Wlroots | Desktop::Portal => {
            Err("This Wayland desktop does not let other programs change display modes.".into())
        }
        Desktop::Unsupported(why) => Err(why.clone()),
    }
}

/// Detects the display server from the environment and by connecting to it.
///
/// `WAYLAND_DISPLAY` is checked first: GNOME and KDE on Wayland also set `DISPLAY` for
/// XWayland, and capturing through XWayland would show only X clients, so there is no silent
/// fallback to X11 in a Wayland session.
pub fn detect() -> Desktop {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_SOCKET").is_some_and(|v| !v.is_empty());
    if wayland {
        return wayland::detect();
    }
    if std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland") {
        return Desktop::Unsupported(
            "This is a Wayland session but WAYLAND_DISPLAY is not set; start the host from the \
             desktop session or pass WAYLAND_DISPLAY and XDG_RUNTIME_DIR to it."
                .into(),
        );
    }
    if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
        return x11::detect();
    }
    Desktop::Unsupported(
        "No graphical session found: neither WAYLAND_DISPLAY nor DISPLAY is set.".into(),
    )
}

/// Lists the connected outputs of the detected desktop.
pub fn outputs() -> Result<Vec<Output>, String> {
    outputs_of(&detect())
}

/// Lists the connected outputs of an already detected desktop.
pub fn outputs_of(desktop: &Desktop) -> Result<Vec<Output>, String> {
    let mut list = match desktop {
        Desktop::X11 => x11::outputs()?,
        Desktop::Wlroots | Desktop::Portal => wayland::outputs()?,
        Desktop::Unsupported(why) => return Err(why.clone()),
    };
    if !list.iter().any(|o| o.primary) {
        // Wayland has no primary output; take the one at the origin, else the first.
        let pick = list
            .iter()
            .position(|o| o.x == 0 && o.y == 0)
            .unwrap_or_default();
        if let Some(o) = list.get_mut(pick) {
            o.primary = true;
        }
    }
    Ok(list)
}

/// Stable, non-zero identifier for a connector name (32-bit FNV-1a).
pub fn output_id(name: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in name.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// Desktop of a Wayland compositor without wlr screencopy: the portal when the session has a
/// RemoteDesktop portal backend, otherwise unsupported with the reason.
fn non_wlr_wayland() -> Desktop {
    let session = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return Desktop::Unsupported(
            "This Wayland compositor needs the desktop portal, but DBUS_SESSION_BUS_ADDRESS is \
             not set; start the host from the desktop session."
                .into(),
        );
    }
    if portal::remote_desktop_available(&session) {
        return Desktop::Portal;
    }
    let name = if session.is_empty() {
        "This Wayland compositor".to_string()
    } else {
        format!("The Wayland compositor ({session})")
    };
    Desktop::Unsupported(format!(
        "{name} offers neither the wlr-screencopy protocol nor a RemoteDesktop desktop portal, \
         so the screen cannot be captured. Supported: X11 sessions, wlroots compositors (Sway, \
         Hyprland, river, labwc), and GNOME or KDE Plasma with xdg-desktop-portal installed."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_and_non_zero() {
        assert_eq!(output_id("DP-1"), output_id("DP-1"));
        assert_ne!(output_id("DP-1"), output_id("DP-2"));
        assert_ne!(output_id(""), 0);
    }
}
