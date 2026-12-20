//! Display server detection and the output list shared by capture, input and display rows, on
//! Linux (X11, wlroots, the desktop portal) and Windows (the display list of
//! `polter-win-media`). Empty on other systems.
#![cfg(any(target_os = "linux", target_os = "windows"))]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "linux")]
mod hyprland;
#[cfg(target_os = "linux")]
mod kde;
#[cfg(target_os = "linux")]
mod mutter;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod sway;
#[cfg(target_os = "linux")]
mod sway_tree;
#[cfg(target_os = "linux")]
mod wayfire;
#[cfg(target_os = "linux")]
mod wayland;
mod win_modes;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod wlr_modes;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
mod x11_virtual;

/// Display server the host runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Desktop {
    /// An X11 session.
    #[cfg(target_os = "linux")]
    X11,
    /// A Wayland compositor with the wlr screencopy protocol.
    #[cfg(target_os = "linux")]
    Wlroots,
    /// A Wayland compositor without the wlr protocols whose session offers the
    /// xdg-desktop-portal RemoteDesktop and ScreenCast interfaces (GNOME, KDE Plasma).
    #[cfg(target_os = "linux")]
    Portal,
    /// The signed-in Windows desktop.
    #[cfg(target_os = "windows")]
    Windows,
    /// Anything else; the text tells the user why.
    Unsupported(String),
}

impl Desktop {
    /// Short name for logs and the status API.
    pub fn label(&self) -> &str {
        match self {
            #[cfg(target_os = "linux")]
            Desktop::X11 => "X11",
            #[cfg(target_os = "linux")]
            Desktop::Wlroots => "Wayland (wlroots)",
            #[cfg(target_os = "linux")]
            Desktop::Portal => "Wayland (portal)",
            #[cfg(target_os = "windows")]
            Desktop::Windows => "Windows",
            Desktop::Unsupported(_) => "unsupported",
        }
    }
}

/// One connected output, in the desktop's global coordinates (logical on Linux, physical
/// pixels of the virtual desktop on Windows).
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// Identifier derived from the connector name (the monitor device path on Windows), stable
    /// across restarts and never 0.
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
    /// Identifier to pass to [`set_mode`] (RandR mode id on X11, list index on Wayland, list
    /// position plus one on Windows).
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
        #[cfg(target_os = "linux")]
        Desktop::X11 => x11::mode_list(id),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => wayland::mode_list(id),
        #[cfg(target_os = "linux")]
        Desktop::Portal => match portal_kind() {
            PortalKind::Gnome => mutter::mode_list(id),
            PortalKind::Kde => kde::mode_list(id),
            PortalKind::Other => wayland::mode_list(id),
        },
        #[cfg(target_os = "windows")]
        Desktop::Windows => windows::mode_list(id),
        Desktop::Unsupported(why) => Err(why.clone()),
    }
}

/// Switches output `id` to mode `mode_id` of its [`mode_list`]. X11 (RandR), wlroots
/// compositors with output management, GNOME (Mutter's display configuration), KDE Plasma
/// (`kscreen-doctor`) and Windows can do this.
pub fn set_mode(desktop: &Desktop, id: u32, mode_id: u32) -> Result<(), String> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => x11::set_mode(id, mode_id),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => wlr_modes::set(id, wlr_modes::Target::Listed(mode_id)),
        #[cfg(target_os = "linux")]
        Desktop::Portal => match portal_kind() {
            PortalKind::Gnome => mutter::set_mode(id, mode_id),
            PortalKind::Kde => kde::set_mode(id, mode_id),
            PortalKind::Other => {
                Err("This Wayland desktop does not let other programs change display modes.".into())
            }
        },
        #[cfg(target_os = "windows")]
        Desktop::Windows => windows::set_mode(id, mode_id),
        Desktop::Unsupported(why) => Err(why.clone()),
    }
}

/// One of the virtual displays the host makes: the user's, or the room made for a shared
/// window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualSlot {
    /// The display the user added.
    Display,
    /// The display that gives a shared window more room than its own display has.
    Room,
}

impl VirtualSlot {
    /// Every slot.
    pub const ALL: [VirtualSlot; 2] = [VirtualSlot::Display, VirtualSlot::Room];

    /// Name of the display, also given to what the display server makes for it.
    pub fn name(self) -> String {
        match self {
            VirtualSlot::Display => format!("{} Display", polter_brand::APP_NAME),
            VirtualSlot::Room => format!("{} Window Room", polter_brand::APP_NAME),
        }
    }

    /// Short key, for file names.
    pub fn key(self) -> &'static str {
        match self {
            VirtualSlot::Display => "display",
            VirtualSlot::Room => "room",
        }
    }
}

#[cfg(target_os = "linux")]
fn slot_names() -> Vec<String> {
    VirtualSlot::ALL.iter().map(|s| s.name()).collect()
}

/// Whether this desktop can make a virtual display: X11 with a spare output or a frameless
/// server (Xvfb, Xvnc), Sway, Hyprland, Wayfire with its IPC, GNOME on Wayland, and KDE Plasma
/// where KWin lets this program make virtual outputs (installed `polter-host.desktop`, OpenGL
/// compositing).
pub fn virtual_offered(desktop: &Desktop) -> bool {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => x11_virtual::offered(),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => match wlr_kind() {
            WlrKind::Sway => sway::offered(),
            WlrKind::Hyprland => hyprland::offered(),
            WlrKind::Wayfire => wayfire::offered(),
            WlrKind::Other => false,
        },
        #[cfg(target_os = "linux")]
        Desktop::Portal => match portal_kind() {
            PortalKind::Gnome => mutter::offered(),
            _ => kde::virtual_offered(),
        },
        _ => false,
    }
}

/// Output id of virtual display `slot`, when it exists.
pub fn virtual_output(desktop: &Desktop, slot: VirtualSlot) -> Option<u32> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => x11_virtual::find(&slot.name(), &slot_names()),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => match wlr_kind() {
            WlrKind::Hyprland => hyprland::find(slot),
            WlrKind::Wayfire => wayfire::find(slot),
            _ => sway::find(slot),
        },
        #[cfg(target_os = "linux")]
        Desktop::Portal => match portal_kind() {
            PortalKind::Gnome => mutter::find_virtual(slot),
            _ => kde::find_virtual(slot),
        },
        _ => {
            let _ = slot;
            None
        }
    }
}

/// Makes virtual display `slot` of `width` x `height` logical pixels, or resizes it; its output
/// id. With `hidpi` the display has twice as many pixels where the desktop scales outputs
/// (Sway, Hyprland, Wayfire, GNOME, KDE); X11 does not scale, so the display has `width` x
/// `height` pixels there. On GNOME and KDE the display lives as long as this process.
pub fn add_virtual(
    desktop: &Desktop,
    slot: VirtualSlot,
    width: u32,
    height: u32,
    hidpi: bool,
) -> Result<u32, String> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => x11_virtual::add(&slot.name(), &slot_names(), width, height),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => match wlr_kind() {
            WlrKind::Hyprland => hyprland::add(slot, width, height, hidpi),
            WlrKind::Wayfire => wayfire::add(slot, width, height, hidpi),
            _ => sway::add(slot, width, height, hidpi),
        },
        #[cfg(target_os = "linux")]
        Desktop::Portal => match portal_kind() {
            PortalKind::Gnome => mutter::add(slot, width, height, hidpi),
            _ => kde::add_virtual(slot, width, height, hidpi),
        },
        _ => {
            let _ = (slot, width, height, hidpi);
            Err("This desktop cannot make a virtual display.".into())
        }
    }
}

/// Removes virtual display `slot`; nothing to do when it does not exist.
pub fn remove_virtual(desktop: &Desktop, slot: VirtualSlot) -> Result<(), String> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => x11_virtual::remove(&slot.name(), &slot_names()),
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => match wlr_kind() {
            WlrKind::Hyprland => hyprland::remove(slot),
            WlrKind::Wayfire => wayfire::remove(slot),
            _ => sway::remove(slot),
        },
        #[cfg(target_os = "linux")]
        Desktop::Portal => match portal_kind() {
            PortalKind::Gnome => mutter::remove(slot),
            _ => kde::remove_virtual(slot),
        },
        _ => {
            let _ = slot;
            Ok(())
        }
    }
}

/// Whether [`set_mode`] can switch modes on this desktop: X11, Windows, wlroots compositors
/// with output management, GNOME, and KDE Plasma with `kscreen-doctor`.
pub fn modes_switchable(desktop: &Desktop) -> bool {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::X11 => true,
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => wlr_modes::available(),
        #[cfg(target_os = "linux")]
        Desktop::Portal => portal_kind() != PortalKind::Other,
        #[cfg(target_os = "windows")]
        Desktop::Windows => true,
        _ => false,
    }
}

/// Gives output `id` of a wlroots compositor a size it does not list, as its virtual (headless)
/// outputs take any size; the compositor picks the refresh rate.
pub fn set_custom_mode(desktop: &Desktop, id: u32, width: u32, height: u32) -> Result<(), String> {
    match desktop {
        #[cfg(target_os = "linux")]
        Desktop::Wlroots => {
            let side = |v: u32| i32::try_from(v).map_err(|_| "The size is too large.".to_string());
            wlr_modes::set(
                id,
                wlr_modes::Target::Custom(side(width)?, side(height)?, 0),
            )
        }
        _ => {
            let _ = (id, width, height);
            Err("This desktop does not take custom display sizes.".into())
        }
    }
}

/// The Windows desktop: a process of the signed-in user always has one.
#[cfg(target_os = "windows")]
pub fn detect() -> Desktop {
    Desktop::Windows
}

/// Detects the display server from the environment and by connecting to it.
///
/// `WAYLAND_DISPLAY` is checked first: GNOME and KDE on Wayland also set `DISPLAY` for
/// XWayland, and capturing through XWayland would show only X clients, so there is no silent
/// fallback to X11 in a Wayland session.
#[cfg(target_os = "linux")]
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
        #[cfg(target_os = "linux")]
        Desktop::X11 => x11::outputs()?,
        #[cfg(target_os = "linux")]
        Desktop::Wlroots | Desktop::Portal => wayland::outputs()?,
        #[cfg(target_os = "windows")]
        Desktop::Windows => windows::outputs()?,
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

/// The X11 outputs of screen `screen_num` over a connection the caller already has open, with
/// the same ids as [`outputs`] gives on X11.
#[cfg(target_os = "linux")]
pub fn x11_outputs_on(
    conn: &impl x11rb::connection::Connection,
    screen_num: usize,
) -> Result<Vec<Output>, String> {
    x11::outputs_on(conn, screen_num)
}

/// Sway's IPC socket (`$SWAYSOCK`), for window sharing on Sway: its layout tree and commands. Each call opens its own connection.
#[cfg(target_os = "linux")]
pub mod sway_ipc {
    use polter_json::Value;

    /// The running Sway's version, major and minor; `None` outside Sway.
    pub fn version() -> Option<(i64, i64)> {
        crate::sway::version()
    }

    /// The layout tree (`get_tree`).
    pub fn tree() -> Result<Value, String> {
        crate::sway::tree()
    }

    /// Runs a command; the first error Sway reports.
    pub fn run(command: &str) -> Result<(), String> {
        crate::sway::run(command)
    }

    pub use crate::sway_tree::{layout_point, Frame, SwayLayout, SwayScreen, SwayUnder, SwayView};

    /// The layout tree read into windows and outputs.
    pub fn layout() -> Result<SwayLayout, String> {
        tree().map(|t| SwayLayout::parse(&t))
    }
}

/// Hyprland's IPC socket, for window sharing on Hyprland: its clients, monitors and commands.
/// Each call opens its own connection.
#[cfg(target_os = "linux")]
pub mod hypr_ipc {
    use polter_json::Value;

    /// Whether this process runs under a Hyprland that answers.
    pub fn running() -> bool {
        crate::hyprland::running()
    }

    /// Whether Hyprland runs with its Lua configuration, which changes how `dispatch` is
    /// written (`hl.dsp.…`) and replaces `keyword`.
    pub fn lua() -> bool {
        crate::hyprland::lua()
    }

    /// The JSON reply of a request (`clients`, `monitors`, `activewindow`, `getoption …`).
    pub fn json(request: &str) -> Result<Value, String> {
        crate::hyprland::json(request)
    }

    /// Runs a command (`dispatch …`, `keyword …`); the error Hyprland reports.
    pub fn run(command: &str) -> Result<(), String> {
        crate::hyprland::run(command)
    }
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

/// Which wlroots-family compositor this is, for what the Wayland protocols do not cover.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WlrKind {
    /// Sway, through `$SWAYSOCK`.
    Sway,
    /// Hyprland, through its IPC socket.
    Hyprland,
    /// Wayfire, through its IPC socket (`$WAYFIRE_SOCKET`).
    Wayfire,
    /// Anything else (river, labwc, niri).
    Other,
}

/// The compositor: Sway when `$SWAYSOCK` answers, Hyprland or Wayfire when its socket does.
/// Asked each time (it is cheap), as tests start a compositor after the process.
#[cfg(target_os = "linux")]
fn wlr_kind() -> WlrKind {
    if sway::version().is_some() {
        WlrKind::Sway
    } else if hyprland::running() {
        WlrKind::Hyprland
    } else if wayfire::running() {
        WlrKind::Wayfire
    } else {
        WlrKind::Other
    }
}

/// Which desktop runs behind the portal, for what the portal does not cover.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortalKind {
    /// GNOME: Mutter's own D-Bus interfaces.
    Gnome,
    /// KDE Plasma with `kscreen-doctor`.
    Kde,
    /// Anything else, or KDE without `kscreen-doctor`.
    Other,
}

/// The desktop behind the portal, found once: GNOME when Mutter's display configuration is on
/// the session bus, KDE when `XDG_CURRENT_DESKTOP` names it and `kscreen-doctor` is installed.
#[cfg(target_os = "linux")]
fn portal_kind() -> PortalKind {
    static KIND: std::sync::OnceLock<PortalKind> = std::sync::OnceLock::new();
    *KIND.get_or_init(|| {
        let kde = std::env::var("XDG_CURRENT_DESKTOP")
            .map(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("kde")))
            .unwrap_or(false);
        if polter_portal::mutter::available() {
            PortalKind::Gnome
        } else if kde && kde::available() {
            PortalKind::Kde
        } else {
            PortalKind::Other
        }
    })
}

/// Desktop of a Wayland compositor without wlr screencopy: the portal when the session has a
/// RemoteDesktop portal backend, otherwise unsupported with the reason.
#[cfg(target_os = "linux")]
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
