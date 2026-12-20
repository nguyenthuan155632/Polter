//! Drop-target probing on Linux and Windows.
//!
//! The probe looks at the window under the point. On X11 the root window or a desktop window
//! (`_NET_WM_WINDOW_TYPE_DESKTOP`) is the desktop, a file manager whose title is the path of a
//! writable folder is that folder, a dock or panel is Downloads, and any other window is an
//! app, which the files reach by paste-at-point (a click there, then the paste shortcut,
//! through the paster the host gives the probe). On Sway the layout tree from its IPC socket
//! says which window is there (a Wayland app id, or an X client's class) in the same way; an
//! empty workspace or a bar is Downloads, since a tiling desktop shows no files on its
//! background and a file put in `~/Desktop` would be out of sight. Other Wayland compositors
//! offer no way to ask which window lies under a point, so there (and on Windows, which does
//! not ask yet) every probe answers Downloads and paste-at-point reports that it did not paste.

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::drop_target::{DropTargetResult, DEFAULT_PASTE_SHORTCUT};

/// Clicks at normalized `(x, y)` of a display and presses the paste shortcut; the flag asks
/// for the terminal shortcut (Control+Shift+V). `true` when the keys went out.
pub type Paster = Arc<dyn Fn(f64, f64, u32, bool) -> bool + Send + Sync>;

/// Drop-target detector and paste-at-point dispatcher. Safe to share between threads.
#[derive(Default)]
pub struct DropTargetProbe {
    paster: Option<Paster>,
}

impl std::fmt::Debug for DropTargetProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DropTargetProbe")
            .field("paster", &self.paster.is_some())
            .finish()
    }
}

impl DropTargetProbe {
    /// Creates a probe that cannot paste.
    pub fn new() -> Self {
        Self::default()
    }

    /// The probe pasting through `paster` (the host's input injection).
    pub fn with_paster(mut self, paster: Paster) -> Self {
        self.paster = Some(paster);
        self
    }

    /// What is under normalized `(unit_x, unit_y)` of `display_id`.
    pub fn probe(&self, unit_x: f64, unit_y: f64, display_id: u32) -> DropTargetResult {
        match under_point(unit_x, unit_y, display_id) {
            Some(under) => target_for(&under, &|p| writable_folder(p)),
            None => DropTargetResult::downloads(),
        }
    }

    /// Clicks the app window at the point and pastes the clipboard into it (Control+Shift+V in
    /// a terminal). `false` where the window under the point is unknown, is not an app, or
    /// there is no paster; the files then stay on the clipboard.
    pub fn paste_at(&self, unit_x: f64, unit_y: f64, display_id: u32) -> bool {
        let Some(paster) = &self.paster else {
            return false;
        };
        let Some(Under::Window { class, .. }) = under_point(unit_x, unit_y, display_id) else {
            return false;
        };
        paster(unit_x, unit_y, display_id, is_terminal(&class))
    }
}

/// What lies under a point, as far as a drop cares.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum Under {
    /// The root window or a desktop window.
    Desktop,
    /// A dock or panel.
    Dock,
    /// A workspace of a tiling compositor where no window is.
    Workspace,
    /// An application window: `WM_CLASS` (instance, class) and title.
    Window {
        class: (String, String),
        title: String,
    },
}

/// The probe's answer for what lies under the point; `folder` checks a candidate folder.
fn target_for(under: &Under, folder: &dyn Fn(&Path) -> Option<PathBuf>) -> DropTargetResult {
    match under {
        Under::Desktop => DropTargetResult::desktop(),
        Under::Dock | Under::Workspace => DropTargetResult::downloads(),
        Under::Window { class, title } => {
            if is_file_manager(class) {
                if let Some(dir) = title_paths(title).iter().find_map(|p| folder(p)) {
                    let label = dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "/".into());
                    return DropTargetResult::with_path("folder", &label, &dir.to_string_lossy());
                }
            }
            let mut app = DropTargetResult::new("app", &app_label(class, title));
            if is_terminal(class) {
                app.paste_keys = TERMINAL_PASTE_SHORTCUT.to_string();
            }
            app
        }
    }
}

/// The paste shortcut of terminals, which paste-at-point presses in them.
const TERMINAL_PASTE_SHORTCUT: &str = "Ctrl+Shift+V";

/// Lower-case `WM_CLASS` names (instance or class) of file managers.
const FILE_MANAGERS: &[&str] = &[
    "nautilus",
    "org.gnome.nautilus",
    "thunar",
    "pcmanfm",
    "pcmanfm-qt",
    "caja",
    "nemo",
    "dolphin",
    "org.kde.dolphin",
    "spacefm",
    "doublecmd",
    "krusader",
];

/// Lower-case `WM_CLASS` names of terminals whose names do not say so.
const TERMINALS: &[&str] = &[
    "konsole",
    "org.kde.konsole",
    "kgx",
    "org.gnome.console",
    "ptyxis",
    "org.gnome.ptyxis",
    "tilix",
    "com.gexperts.tilix",
    "terminator",
    "terminology",
    "alacritty",
    "org.alacritty",
    "kitty",
    "foot",
    "footclient",
    "wezterm",
    "org.wezfurlong.wezterm",
    "st",
    "st-256color",
    "guake",
    "tilda",
    "sakura",
    "contour",
    "blackbox",
    "com.raggesilver.blackbox",
    "ghostty",
    "com.mitchellh.ghostty",
];

fn class_names(class: &(String, String)) -> [String; 2] {
    [class.0.to_lowercase(), class.1.to_lowercase()]
}

fn is_file_manager(class: &(String, String)) -> bool {
    class_names(class)
        .iter()
        .any(|n| FILE_MANAGERS.contains(&n.as_str()))
}

/// Whether a window with this `WM_CLASS` is a terminal, whose Control+V reaches the program
/// inside instead of pasting.
fn is_terminal(class: &(String, String)) -> bool {
    class_names(class).iter().any(|n| {
        TERMINALS.contains(&n.as_str())
            || n.contains("terminal")
            || n.ends_with("term")
            || n.contains("rxvt")
    })
}

/// Folders a file manager's title may name: the whole title, or what comes before a
/// ` - ` or ` — ` suffix such as the program's name; absolute or from `~`.
fn title_paths(title: &str) -> Vec<PathBuf> {
    let mut parts = vec![title.trim()];
    for separator in [" — ", " - "] {
        if let Some((head, _)) = title.rsplit_once(separator) {
            parts.push(head.trim());
        }
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    let mut paths = Vec::new();
    for part in parts {
        let path = if part.starts_with('/') {
            PathBuf::from(part)
        } else if let (Some(rest), Some(home)) = (part.strip_prefix('~'), home.as_ref()) {
            if !(rest.is_empty() || rest.starts_with('/')) {
                continue;
            }
            Path::new(home).join(rest.trim_start_matches('/'))
        } else {
            continue;
        };
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// The canonical path of `path` when it is an existing folder this user may write to.
fn writable_folder(path: &Path) -> Option<PathBuf> {
    let dir = std::fs::canonicalize(path).ok()?;
    if !dir.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is a valid NUL-terminated path for the duration of the call.
        if unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0 {
            return None;
        }
    }
    Some(dir)
}

/// The name shown for an app window: its `WM_CLASS` class without a reverse-domain prefix,
/// else its instance, else its title.
fn app_label(class: &(String, String), title: &str) -> String {
    let name = [&class.1, &class.0]
        .into_iter()
        .map(|n| n.trim())
        .find(|n| !n.is_empty())
        .map(|n| n.rsplit('.').next().unwrap_or(n).replace(['-', '_'], " "));
    match name {
        Some(n) if !n.trim().is_empty() => {
            let mut chars = n.trim().chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
        _ if !title.trim().is_empty() => title.trim().to_string(),
        _ => "App".into(),
    }
}

/// What lies under normalized `(unit_x, unit_y)` of `display_id`; `None` where that cannot be
/// known (Wayland but Sway, Windows, no display server).
#[cfg(target_os = "linux")]
fn under_point(unit_x: f64, unit_y: f64, display_id: u32) -> Option<Under> {
    match polter_desktop::detect() {
        polter_desktop::Desktop::X11 => {
            let outputs = polter_desktop::outputs().ok()?;
            let output = outputs
                .iter()
                .find(|o| o.id == display_id)
                .or_else(|| outputs.iter().find(|o| o.primary))
                .or_else(|| outputs.first())?;
            let (x, y) = x11::root_point(output, unit_x, unit_y)?;
            x11::under(x, y)
        }
        polter_desktop::Desktop::Wlroots => {
            let layout = polter_desktop::sway_ipc::layout().ok()?;
            sway_under(&layout, unit_x, unit_y, display_id)
        }
        _ => None,
    }
}

/// What lies under normalized `(unit_x, unit_y)` of `display_id` (else of the focused output)
/// in Sway's layout. Windows of this process are passed over.
#[cfg(target_os = "linux")]
fn sway_under(
    layout: &polter_desktop::sway_ipc::SwayLayout,
    unit_x: f64,
    unit_y: f64,
    display_id: u32,
) -> Option<Under> {
    use polter_desktop::sway_ipc::{layout_point, SwayUnder};
    let screen = layout
        .screen(display_id)
        .or_else(|| layout.screens.first())?;
    let (x, y) = layout_point(screen, unit_x, unit_y)?;
    let me = i32::try_from(std::process::id()).unwrap_or(0);
    Some(match layout.under(screen, x, y, me) {
        SwayUnder::Window(view) => {
            let class = if view.app_id.is_empty() {
                (view.instance.clone(), view.class.clone())
            } else {
                (view.app_id.clone(), view.app_id.clone())
            };
            Under::Window {
                class,
                title: view.title.clone(),
            }
        }
        SwayUnder::Workspace => Under::Workspace,
        SwayUnder::Bar => Under::Dock,
    })
}

#[cfg(not(target_os = "linux"))]
fn under_point(_unit_x: f64, _unit_y: f64, _display_id: u32) -> Option<Under> {
    None
}

#[cfg(target_os = "linux")]
mod x11 {
    //! The window under a root point, read with plain core requests.

    use polter_desktop::Output;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt as _, MapState, Window, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;

    use super::Under;

    /// Most levels searched below a top-level window for its client window.
    const CLIENT_DEPTH: usize = 6;

    /// The root-window pixel of a normalized point of `output` (on X11 a logical point is a
    /// pixel).
    pub(super) fn root_point(output: &Output, unit_x: f64, unit_y: f64) -> Option<(i16, i16)> {
        if !unit_x.is_finite() || !unit_y.is_finite() || output.width == 0 || output.height == 0 {
            return None;
        }
        let along = |unit: f64, start: i32, size: u32| -> i16 {
            let v = f64::from(start) + unit.clamp(0.0, 1.0) * f64::from(size.saturating_sub(1));
            v.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
        };
        Some((
            along(unit_x, output.x, output.width),
            along(unit_y, output.y, output.height),
        ))
    }

    struct Atoms {
        wm_state: Atom,
        window_type: Atom,
        type_desktop: Atom,
        type_dock: Atom,
        net_name: Atom,
        utf8: Atom,
        pid: Atom,
    }

    fn atoms(conn: &RustConnection) -> Option<Atoms> {
        let names = [
            "WM_STATE",
            "_NET_WM_WINDOW_TYPE",
            "_NET_WM_WINDOW_TYPE_DESKTOP",
            "_NET_WM_WINDOW_TYPE_DOCK",
            "_NET_WM_NAME",
            "UTF8_STRING",
            "_NET_WM_PID",
        ];
        let cookies: Vec<_> = names
            .iter()
            .map(|n| conn.intern_atom(false, n.as_bytes()).ok())
            .collect();
        let mut got = Vec::new();
        for cookie in cookies {
            got.push(cookie?.reply().ok()?.atom);
        }
        Some(Atoms {
            wm_state: got[0],
            window_type: got[1],
            type_desktop: got[2],
            type_dock: got[3],
            net_name: got[4],
            utf8: got[5],
            pid: got[6],
        })
    }

    fn property(conn: &RustConnection, window: Window, name: Atom, kind: Atom) -> Option<Vec<u8>> {
        let reply = conn
            .get_property(false, window, name, kind, 0, 4096)
            .ok()?
            .reply()
            .ok()?;
        (reply.type_ != u32::from(AtomEnum::NONE)).then_some(reply.value)
    }

    fn atom_list(conn: &RustConnection, window: Window, name: Atom) -> Vec<Atom> {
        conn.get_property(false, window, name, AtomEnum::ATOM, 0, 64)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    /// The window inside `top` (itself included) that carries `WM_STATE`, found breadth first.
    fn client_of(conn: &RustConnection, atoms: &Atoms, top: Window) -> Option<Window> {
        let mut level = vec![top];
        for _ in 0..CLIENT_DEPTH {
            let mut next = Vec::new();
            for w in level {
                if property(conn, w, atoms.wm_state, AtomEnum::ANY.into()).is_some() {
                    return Some(w);
                }
                if let Some(tree) = conn.query_tree(w).ok().and_then(|c| c.reply().ok()) {
                    next.extend(tree.children);
                }
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
        None
    }

    /// What lies under root point `(x, y)`: the topmost viewable top-level window there that is
    /// not a popup (override-redirect) and not one of this process.
    pub(super) fn under(x: i16, y: i16) -> Option<Under> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let atoms = atoms(&conn)?;
        let tree = conn.query_tree(root).ok()?.reply().ok()?;
        let me = std::process::id();
        let looks: Vec<_> = tree
            .children
            .iter()
            .map(|&w| {
                (
                    w,
                    conn.get_window_attributes(w).ok(),
                    conn.get_geometry(w).ok(),
                )
            })
            .collect();
        // Children come bottom to top.
        let mut found = Vec::new();
        for (w, attrs, geometry) in looks {
            let (Some(attrs), Some(geometry)) = (attrs, geometry) else {
                continue;
            };
            let (Ok(attrs), Ok(g)) = (attrs.reply(), geometry.reply()) else {
                continue;
            };
            if attrs.map_state != MapState::VIEWABLE
                || attrs.class != WindowClass::INPUT_OUTPUT
                || attrs.override_redirect
            {
                continue;
            }
            let span = |start: i16, size: u16| {
                let start = i32::from(start);
                start..start + i32::from(size) + 2 * i32::from(g.border_width)
            };
            if span(g.x, g.width).contains(&i32::from(x))
                && span(g.y, g.height).contains(&i32::from(y))
            {
                found.push(w);
            }
        }
        for &top in found.iter().rev() {
            let client = client_of(&conn, &atoms, top).unwrap_or(top);
            let pid = property(&conn, client, atoms.pid, AtomEnum::CARDINAL.into()).and_then(|v| {
                v.get(..4)
                    .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            });
            if pid == Some(me) {
                continue;
            }
            let types = atom_list(&conn, client, atoms.window_type);
            if types.contains(&atoms.type_desktop) {
                return Some(Under::Desktop);
            }
            if types.contains(&atoms.type_dock) {
                return Some(Under::Dock);
            }
            let class = property(
                &conn,
                client,
                AtomEnum::WM_CLASS.into(),
                AtomEnum::STRING.into(),
            )
            .map(|v| {
                let mut parts = v
                    .split(|&b| b == 0)
                    .map(|p| String::from_utf8_lossy(p).into_owned());
                (
                    parts.next().unwrap_or_default(),
                    parts.next().unwrap_or_default(),
                )
            })
            .unwrap_or_default();
            let title = property(&conn, client, atoms.net_name, atoms.utf8)
                .or_else(|| {
                    property(
                        &conn,
                        client,
                        AtomEnum::WM_NAME.into(),
                        AtomEnum::STRING.into(),
                    )
                })
                .map(|v| String::from_utf8_lossy(&v).into_owned())
                .unwrap_or_default();
            return Some(Under::Window { class, title });
        }
        Some(Under::Desktop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(instance: &str, class: &str, title: &str) -> Under {
        Under::Window {
            class: (instance.into(), class.into()),
            title: title.into(),
        }
    }

    /// Only `/srv/share` and `~/Work` are folders here.
    fn known_folder(path: &Path) -> Option<PathBuf> {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        [PathBuf::from("/srv/share"), home.join("Work")]
            .into_iter()
            .find(|p| p == path)
    }

    #[test]
    fn the_desktop_docks_and_apps_get_their_answers() {
        let desktop = target_for(&Under::Desktop, &known_folder);
        assert_eq!(desktop.kind, "desktop");
        assert_eq!(desktop.label, "Desktop");
        assert_eq!(target_for(&Under::Dock, &known_folder).kind, "downloads");

        let app = target_for(&window("gedit", "Gedit", "notes"), &known_folder);
        assert_eq!(app.kind, "app");
        assert_eq!(app.label, "Gedit");
        assert_eq!(app.path, None);
        assert_eq!(
            app.to_json(),
            "{\"kind\":\"app\",\"label\":\"Gedit\",\"pasteShortcut\":\"Ctrl+V\"}"
        );
        // A terminal shows the shortcut paste-at-point presses there.
        let terminal = target_for(&window("xterm", "XTerm", "bash"), &known_folder);
        assert_eq!(terminal.label, "XTerm");
        assert_eq!(terminal.paste_keys, "Ctrl+Shift+V");
        // An app whose title is a folder is still an app.
        let editor = target_for(&window("gedit", "Gedit", "/srv/share"), &known_folder);
        assert_eq!(editor.kind, "app");
    }

    #[test]
    fn file_managers_name_their_folder_only_when_the_title_is_one() {
        let found = target_for(
            &window("thunar", "Thunar", "/srv/share - File Manager"),
            &known_folder,
        );
        assert_eq!(found.kind, "folder");
        assert_eq!(found.label, "share");
        assert_eq!(found.path.as_deref(), Some("/srv/share"));
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let tilde = target_for(&window("pcmanfm", "Pcmanfm", "~/Work"), &known_folder);
        assert_eq!(tilde.path, Some(home.join("Work").to_string_lossy().into()));

        // A folder name alone, or a folder that is not there, is not enough: paste instead.
        let named = target_for(
            &window("org.gnome.Nautilus", "org.gnome.Nautilus", "Documents"),
            &known_folder,
        );
        assert_eq!(named.kind, "app");
        assert_eq!(named.label, "Nautilus");
        let missing = target_for(&window("nemo", "Nemo", "/srv/gone"), &known_folder);
        assert_eq!(missing.kind, "app");
    }

    #[test]
    fn title_paths_take_the_title_or_its_head() {
        assert_eq!(
            title_paths("/a/b - Files"),
            vec![PathBuf::from("/a/b - Files"), PathBuf::from("/a/b")]
        );
        assert_eq!(title_paths("/a — Dolphin")[1], PathBuf::from("/a"));
        assert!(title_paths("Documents").is_empty());
        assert!(title_paths("~user/x").is_empty());
    }

    #[test]
    fn real_folders_must_exist_and_be_writable() {
        let dir = std::env::temp_dir();
        assert!(writable_folder(&dir).is_some());
        assert!(writable_folder(&dir.join("polter-no-such-folder")).is_none());
        let file = dir.join(format!("polter-probe-{}", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        assert!(writable_folder(&file).is_none());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn terminals_are_told_apart() {
        for (instance, class) in [
            ("xterm", "XTerm"),
            ("gnome-terminal-server", "Gnome-terminal"),
            ("konsole", "konsole"),
            ("org.gnome.Console", "Kgx"),
            ("Alacritty", "Alacritty"),
            ("kitty", "kitty"),
            ("urxvt", "URxvt"),
            ("xfce4-terminal", "Xfce4-terminal"),
        ] {
            assert!(is_terminal(&(instance.into(), class.into())), "{class}");
        }
        for (instance, class) in [("Navigator", "firefox"), ("gedit", "Gedit"), ("", "")] {
            assert!(!is_terminal(&(instance.into(), class.into())), "{class}");
        }
    }

    #[test]
    fn app_labels_are_short_names() {
        let label = |i: &str, c: &str, t: &str| app_label(&(i.into(), c.into()), t);
        assert_eq!(label("Navigator", "firefox", "Mozilla Firefox"), "Firefox");
        assert_eq!(
            label("google-chrome", "Google-chrome", "x"),
            "Google chrome"
        );
        assert_eq!(
            label("org.gnome.TextEditor", "org.gnome.TextEditor", ""),
            "TextEditor"
        );
        assert_eq!(label("", "", "Untitled 1"), "Untitled 1");
        assert_eq!(label("", "", " "), "App");
    }

    #[test]
    fn without_a_known_window_nothing_is_pasted() {
        let calls = Arc::new(std::sync::Mutex::new(0));
        let seen = calls.clone();
        let probe = DropTargetProbe::new().with_paster(Arc::new(move |_, _, _, _| {
            *seen.lock().unwrap() += 1;
            true
        }));
        // Off every display, or with no window system to ask: no window is known.
        assert!(!probe.paste_at(f64::NAN, 0.5, 0));
        assert!(!DropTargetProbe::new().paste_at(0.5, 0.5, 0));
        if under_point(0.5, 0.5, 0).is_none() {
            let found = probe.probe(0.5, 0.5, 0);
            assert_eq!(found.kind, "downloads");
            assert!(!probe.paste_at(0.5, 0.5, 0));
            assert_eq!(*calls.lock().unwrap(), 0);
        }
    }

    /// Sway's tree read for a drop: an app id or an X class, terminals told apart, a file
    /// manager showing a folder, and Downloads where no window is.
    #[cfg(target_os = "linux")]
    #[test]
    fn sway_windows_under_a_point() {
        let tree = br#"{"type": "root", "focus": [3], "nodes": [
          {"id": 3, "type": "output", "name": "HEADLESS-1", "current_workspace": "1",
           "rect": {"x": 0, "y": 0, "width": 1000, "height": 500}, "focus": [4],
           "nodes": [{"id": 4, "type": "workspace", "name": "1", "num": 1, "focus": [5, 6],
             "rect": {"x": 0, "y": 20, "width": 1000, "height": 480},
             "nodes": [
               {"id": 5, "type": "con", "pid": 70, "app_id": "foot", "name": "~",
                "border": "pixel", "visible": true,
                "rect": {"x": 0, "y": 20, "width": 400, "height": 480},
                "window_rect": {"x": 0, "y": 0, "width": 400, "height": 480}},
               {"id": 6, "type": "con", "pid": 71, "app_id": null, "name": "/tmp - File Manager",
                "window_properties": {"class": "Thunar", "instance": "thunar"},
                "border": "pixel", "visible": true,
                "rect": {"x": 400, "y": 20, "width": 300, "height": 480},
                "window_rect": {"x": 0, "y": 0, "width": 300, "height": 480}}],
             "floating_nodes": []}]}]}"#;
        let layout =
            polter_desktop::sway_ipc::SwayLayout::parse(&polter_json::parse(tree).unwrap());
        let display = polter_desktop::output_id("HEADLESS-1");
        let foot = sway_under(&layout, 0.2, 0.5, display).unwrap();
        assert_eq!(foot, window("foot", "foot", "~"));
        let Under::Window { class, .. } = &foot else {
            unreachable!()
        };
        assert!(is_terminal(class));
        assert_eq!(target_for(&foot, &known_folder).label, "Foot");
        let thunar = sway_under(&layout, 0.5, 0.5, 0).unwrap();
        assert_eq!(thunar, window("thunar", "Thunar", "/tmp - File Manager"));
        let tmp = writable_folder(Path::new("/tmp")).unwrap();
        let found = target_for(&thunar, &|p| (p == Path::new("/tmp")).then(|| tmp.clone()));
        assert_eq!(found.kind, "folder");
        assert_eq!(
            sway_under(&layout, 0.9, 0.5, display),
            Some(Under::Workspace)
        );
        assert_eq!(sway_under(&layout, 0.9, 0.0, display), Some(Under::Dock));
        assert_eq!(
            target_for(&Under::Workspace, &known_folder).kind,
            "downloads"
        );
        assert_eq!(sway_under(&layout, f64::NAN, 0.5, display), None);
    }

    /// The window under a point on a bare X server (Xvfb in the development container, no
    /// window manager to move the windows); skipped otherwise.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_windows_under_a_point() {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
        };
        use x11rb::wrapper::ConnectionExt as _;

        if std::env::var_os("DISPLAY").is_none() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
            eprintln!("no X display: skipped");
            return;
        }
        let (conn, screen) = x11rb::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        let wm_check = conn
            .intern_atom(false, b"_NET_SUPPORTING_WM_CHECK")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        let wm = conn
            .get_property(false, root, wm_check, AtomEnum::WINDOW, 0, 1)
            .unwrap()
            .reply()
            .unwrap();
        if !wm.value.is_empty() {
            eprintln!("a window manager runs: skipped");
            return;
        }
        let atom = |name: &str| {
            conn.intern_atom(false, name.as_bytes())
                .unwrap()
                .reply()
                .unwrap()
                .atom
        };
        let (window_type, desktop_type, pid) = (
            atom("_NET_WM_WINDOW_TYPE"),
            atom("_NET_WM_WINDOW_TYPE_DESKTOP"),
            atom("_NET_WM_PID"),
        );
        let make = |x: i16, y: i16, w: u16, h: u16, popup: bool, class: &[u8]| {
            let id = conn.generate_id().unwrap();
            let aux = CreateWindowAux::new().override_redirect(u32::from(popup));
            conn.create_window(
                0,
                id,
                root,
                x,
                y,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )
            .unwrap();
            conn.change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                class,
            )
            .unwrap();
            id
        };
        // Bottom to top: a desktop window, an app, a window of this process over the app, and a
        // popup over everything.
        let desktop = make(0, 0, 600, 400, false, b"desktop_window\0Nautilus\0");
        conn.change_property32(
            PropMode::REPLACE,
            desktop,
            window_type,
            AtomEnum::ATOM,
            &[desktop_type],
        )
        .unwrap();
        let app = make(50, 50, 200, 100, false, b"xterm\0XTerm\0");
        conn.change_property8(
            PropMode::REPLACE,
            app,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"shell",
        )
        .unwrap();
        let own = make(60, 60, 20, 20, false, b"polter\0Polter\0");
        conn.change_property32(
            PropMode::REPLACE,
            own,
            pid,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )
        .unwrap();
        let popup = make(200, 120, 20, 20, true, b"menu\0Menu\0");
        for w in [desktop, app, own, popup] {
            conn.map_window(w).unwrap();
        }
        conn.flush().unwrap();
        conn.get_input_focus().unwrap().reply().unwrap();

        let xterm = Under::Window {
            class: ("xterm".into(), "XTerm".into()),
            title: "shell".into(),
        };
        assert_eq!(x11::under(100, 80), Some(xterm.clone()));
        assert_eq!(x11::under(65, 65), Some(xterm.clone()));
        assert_eq!(x11::under(205, 125), Some(xterm));
        assert_eq!(x11::under(400, 300), Some(Under::Desktop));
        for w in [desktop, app, own, popup] {
            conn.destroy_window(w).unwrap();
        }
        conn.flush().unwrap();
    }
}
