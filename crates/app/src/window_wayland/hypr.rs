//! Hyprland, through its IPC socket (`polter_desktop::hypr_ipc`): `clients` gives every
//! window's frame (content, in layout points; Hyprland draws its border outside it), workspace,
//! monitor and place in the focus history, `monitors` the outputs with their reserved edges.
//! A window is fitted by making it floating and giving it a size and place, put back in the
//! tiling when its tiled size is asked for again, and raised by focusing it; the commands are
//! written as dispatchers (`setfloating`, `resizewindowpixel exact`, `movewindowpixel exact`,
//! `settiled`, `focuswindow`) or, under the Lua configuration of Hyprland 0.55 and later, as
//! `hl.dsp.window.float`, `.resize`, `.move` and `hl.dsp.focus` ([`Dialect`]).
//!
//! Capture names a window by its ext-foreign-toplevel identifier. Hyprland 0.51 and later
//! give each client a `stableId` that is that identifier. Before, the identifier was
//! `<handle>-><address>` (hexadecimal), so a client is matched by its address in it; an
//! identifier of another shape falls back to class and title, in the order both lists give.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use polter_desktop::hypr_ipc;
use polter_json::{Object, Value};

use super::lock;
use crate::window::{Rect, WindowInfo, WindowSystem, SMALLEST_LISTED};

/// Longest wait for Hyprland to carry out a move or resize.
const SETTLE_LIMIT: Duration = Duration::from_millis(600);
/// Wait between two readings of a window that is being moved.
const SETTLE_PAUSE: Duration = Duration::from_millis(15);
/// Size tolerance of "the window has its tiled size again", in points.
const TILED_SLOP: f64 = 2.0;

/// How commands are written: dispatchers, or Lua under the Lua configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    Dispatchers,
    Lua,
}

/// One window of Hyprland's `clients`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Client {
    pub address: u64,
    /// The ext-foreign-toplevel identifier (Hyprland 0.51 and later).
    pub stable: Option<String>,
    /// Window number: the hash of the toplevel identifier; 0 until matched.
    pub id: u32,
    pub pid: i32,
    pub app: String,
    /// Title; private, never logged.
    pub title: String,
    /// Content area in layout coordinates.
    pub frame: Rect,
    pub floating: bool,
    pub fullscreen: bool,
    /// An inactive window of a group (tabbed).
    pub hidden: bool,
    /// Workspace number; 0 for a named or special one without a number.
    pub workspace: i64,
    /// Workspace name, unique among workspaces.
    pub workspace_name: String,
    pub monitor: i64,
    /// Place in the focus history: 0 for the window focused last.
    pub recency: i64,
    /// On a workspace a monitor shows, and not hidden in a group.
    pub visible: bool,
}

/// One monitor of Hyprland's `monitors`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Monitor {
    pub id: i64,
    pub name: String,
    /// Logical bounds.
    pub bounds: Rect,
    /// The bounds less the edges bars reserve.
    pub usable: Rect,
    pub scale: f64,
    /// Name of the workspace shown.
    pub workspace: String,
    /// Name of the special workspace shown over it, empty when none.
    pub special: String,
    pub focused: bool,
}

/// Hyprland's clients and monitors as window sharing reads them.
#[derive(Debug, Default)]
pub(super) struct Layout {
    /// Matched windows front to back: visible ones first, the focused monitor first, full
    /// screen and floating windows before tiled ones, the most recently focused first.
    pub clients: Vec<Client>,
    pub monitors: Vec<Monitor>,
}

/// A client address as Hyprland writes it (`0x55d0c3a1b2c0`).
pub(super) fn parse_address(text: &str) -> Option<u64> {
    let hex = text.trim().strip_prefix("0x").unwrap_or(text.trim());
    u64::from_str_radix(hex, 16).ok().filter(|a| *a != 0)
}

/// The window address in a Hyprland ext-foreign-toplevel identifier (`<handle>-><address>`).
pub(super) fn identifier_address(identifier: &str) -> Option<u64> {
    let (_, address) = identifier.split_once("->")?;
    parse_address(address)
}

fn pair(o: &Object, key: &str) -> Option<(f64, f64)> {
    let list = o.array(key)?;
    Some((list.first()?.as_f64()?, list.get(1)?.as_f64()?))
}

/// A full-screen state: a bool before Hyprland 0.42, a mode (0 none, 1 maximized, 2 full
/// screen) since.
fn full_screen(value: Option<&Value>) -> bool {
    match value {
        Some(v) => v.as_bool().unwrap_or(false) || v.as_i64().is_some_and(|m| m != 0),
        None => false,
    }
}

fn monitor_of(o: &Object) -> Option<Monitor> {
    let scale = o.double("scale").filter(|s| *s > 0.0).unwrap_or(1.0);
    let (mut width, mut height) = (o.double("width")? / scale, o.double("height")? / scale);
    // Turned by a quarter: the layout sees the mode's sides swapped.
    if o.int("transform").unwrap_or(0) % 2 == 1 {
        std::mem::swap(&mut width, &mut height);
    }
    let bounds = Rect::new(o.double("x")?, o.double("y")?, width, height);
    let reserved: Vec<f64> = o
        .array("reserved")
        .map(|r| r.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    let usable = match reserved[..] {
        [left, top, right, bottom] => Rect::new(
            bounds.x + left,
            bounds.y + top,
            (bounds.width - left - right).max(0.0),
            (bounds.height - top - bottom).max(0.0),
        ),
        _ => bounds,
    };
    let workspace = |key: &str| {
        o.object(key)
            .and_then(|w| w.str("name"))
            .unwrap_or_default()
            .to_string()
    };
    Some(Monitor {
        id: o.int("id")?,
        name: o.str("name")?.to_string(),
        bounds,
        usable,
        scale,
        workspace: workspace("activeWorkspace"),
        special: workspace("specialWorkspace"),
        focused: o.bool("focused").unwrap_or(false),
    })
}

fn client_of(o: &Object) -> Option<Client> {
    if o.bool("mapped") == Some(false) {
        return None;
    }
    let (x, y) = pair(o, "at")?;
    let (width, height) = pair(o, "size")?;
    let class = o.str("class").filter(|c| !c.is_empty());
    let app = class.or(o.str("initialClass")).unwrap_or_default();
    let workspace = o.object("workspace");
    Some(Client {
        address: parse_address(o.str("address")?)?,
        stable: o
            .str("stableId")
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        id: 0,
        pid: o
            .int("pid")
            .and_then(|p| i32::try_from(p).ok())
            .filter(|p| *p > 0)
            .unwrap_or(0),
        app: app.to_string(),
        title: o.str("title").unwrap_or_default().to_string(),
        frame: Rect::new(x, y, width, height),
        floating: o.bool("floating").unwrap_or(false),
        fullscreen: full_screen(o.get("fullscreen")),
        hidden: o.bool("hidden").unwrap_or(false),
        workspace: workspace.and_then(|w| w.int("id")).unwrap_or(0),
        workspace_name: workspace
            .and_then(|w| w.str("name"))
            .unwrap_or_default()
            .to_string(),
        monitor: o.int("monitor").unwrap_or(-1),
        recency: o.int("focusHistoryID").unwrap_or(i64::MAX),
        visible: false,
    })
}

impl Layout {
    /// The layout of `clients` and `monitors` replies, its windows numbered by `number`
    /// (`None` drops the window).
    pub(super) fn parse(
        clients: &Value,
        monitors: &Value,
        mut number: impl FnMut(&Client) -> Option<u32>,
    ) -> Layout {
        let monitors: Vec<Monitor> = monitors
            .as_array()
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_object)
                    .filter(|m| m.bool("disabled") != Some(true))
                    .filter_map(monitor_of)
                    .collect()
            })
            .unwrap_or_default();
        let mut list: Vec<Client> = clients
            .as_array()
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_object)
                    .filter_map(client_of)
                    .collect()
            })
            .unwrap_or_default();
        for client in &mut list {
            let name = &client.workspace_name;
            client.visible = !client.hidden
                && !name.is_empty()
                && monitors
                    .iter()
                    .any(|m| m.workspace == *name || m.special == *name);
        }
        let mut list: Vec<Client> = list
            .into_iter()
            .filter_map(|mut c| {
                c.id = number(&c)?;
                Some(c)
            })
            .collect();
        let focused = monitors.iter().find(|m| m.focused).map(|m| m.id);
        list.sort_by_key(|c| {
            (
                !c.visible,
                Some(c.monitor) != focused,
                !c.fullscreen,
                !c.floating,
                c.recency,
            )
        });
        Layout {
            clients: list,
            monitors,
        }
    }

    pub(super) fn client(&self, id: u32) -> Option<&Client> {
        self.clients.iter().find(|c| c.id == id)
    }

    pub(super) fn screen(&self, display: u32) -> Option<&Monitor> {
        self.monitors
            .iter()
            .find(|m| polter_desktop::output_id(&m.name) == display)
    }

    /// The display a window belongs to: its monitor, or the first one.
    pub(super) fn display_of(&self, client: &Client) -> u32 {
        let monitor = self
            .monitors
            .iter()
            .find(|m| m.id == client.monitor)
            .or(self.monitors.first());
        polter_desktop::output_id(monitor.map_or("", |m| m.name.as_str()))
    }
}

/// Window numbers of client addresses, from the toplevel list.
#[derive(Debug, Default)]
pub(super) struct Numbers {
    by_address: HashMap<u64, u32>,
}

impl Numbers {
    /// Matches every client of `clients` (address, class, title) to a toplevel: by the address
    /// in its identifier, else by class and title in list order.
    pub(super) fn learn(
        &mut self,
        clients: &[(u64, String, String)],
        toplevels: &[polter_media::toplevel::Toplevel],
    ) {
        let mut taken = vec![false; toplevels.len()];
        for (i, t) in toplevels.iter().enumerate() {
            if let Some(address) = identifier_address(&t.identifier) {
                if clients.iter().any(|(a, _, _)| *a == address) {
                    self.by_address.insert(address, t.id);
                    taken[i] = true;
                }
            }
        }
        for (address, class, title) in clients {
            if self.by_address.contains_key(address) {
                continue;
            }
            let found = toplevels
                .iter()
                .enumerate()
                .position(|(i, t)| !taken[i] && t.app_id == *class && t.title == *title);
            if let Some(i) = found {
                taken[i] = true;
                self.by_address.insert(*address, toplevels[i].id);
            }
        }
    }

    pub(super) fn get(&self, address: u64) -> Option<u32> {
        self.by_address.get(&address).copied()
    }

    /// Forgets windows that are gone.
    pub(super) fn keep(&mut self, addresses: &[u64]) {
        self.by_address.retain(|a, _| addresses.contains(a));
    }
}

fn same_frame(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() < 0.5
        && (a.y - b.y).abs() < 0.5
        && (a.width - b.width).abs() < 0.5
        && (a.height - b.height).abs() < 0.5
}

/// The command that makes a client floating, or tiled again.
pub(super) fn float_command(dialect: Dialect, address: u64, floating: bool) -> String {
    match (dialect, floating) {
        (Dialect::Dispatchers, true) => format!("dispatch setfloating address:0x{address:x}"),
        (Dialect::Dispatchers, false) => format!("dispatch settiled address:0x{address:x}"),
        (Dialect::Lua, on) => format!(
            "dispatch hl.dsp.window.float({{action = \"{}\", window = \"address:0x{address:x}\"}})",
            if on { "enable" } else { "disable" }
        ),
    }
}

/// The commands that give a floating client the content frame `frame`, in global points.
pub(super) fn place_commands(dialect: Dialect, address: u64, frame: Rect) -> [String; 2] {
    let (w, h) = (
        frame.width.round().max(1.0) as i64,
        frame.height.round().max(1.0) as i64,
    );
    let (x, y) = (frame.x.round() as i64, frame.y.round() as i64);
    match dialect {
        Dialect::Dispatchers => [
            format!("dispatch resizewindowpixel exact {w} {h},address:0x{address:x}"),
            format!("dispatch movewindowpixel exact {x} {y},address:0x{address:x}"),
        ],
        Dialect::Lua => [
            format!(
                "dispatch hl.dsp.window.resize({{x = {w}, y = {h}, window = \"address:0x{address:x}\"}})"
            ),
            format!(
                "dispatch hl.dsp.window.move({{x = {x}, y = {y}, window = \"address:0x{address:x}\"}})"
            ),
        ],
    }
}

/// The command that focuses a client (and shows its workspace).
pub(super) fn focus_command(dialect: Dialect, address: u64) -> String {
    match dialect {
        Dialect::Dispatchers => format!("dispatch focuswindow address:0x{address:x}"),
        Dialect::Lua => {
            format!("dispatch hl.dsp.focus({{window = \"address:0x{address:x}\"}})")
        }
    }
}

/// The IPC socket as window sharing uses it; a stand-in in tests.
pub(super) trait Ipc: Send + Sync {
    /// The JSON reply of a request (`clients`, `monitors`, …).
    fn json(&self, request: &str) -> Result<Value, String>;
    /// Runs a command; the error Hyprland reports.
    fn run(&self, command: &str) -> Result<(), String>;
    /// Whether Hyprland runs with its Lua configuration.
    fn lua(&self) -> bool;
}

/// Hyprland's own socket.
struct Socket;

impl Ipc for Socket {
    fn json(&self, request: &str) -> Result<Value, String> {
        hypr_ipc::json(request)
    }
    fn run(&self, command: &str) -> Result<(), String> {
        hypr_ipc::run(command)
    }
    fn lua(&self) -> bool {
        hypr_ipc::lua()
    }
}

/// Hyprland, through its IPC socket.
pub(crate) struct HyprWindows {
    ipc: Box<dyn Ipc>,
    /// Frames of windows this host made floating to fit them, as they were in the tiling.
    tiled: Mutex<HashMap<u32, Rect>>,
    numbers: Mutex<Numbers>,
    dialect: std::sync::OnceLock<Dialect>,
    own_pid: i32,
}

impl HyprWindows {
    pub(crate) fn new() -> HyprWindows {
        Self::over(Box::new(Socket))
    }

    pub(super) fn over(ipc: Box<dyn Ipc>) -> HyprWindows {
        HyprWindows {
            ipc,
            tiled: Mutex::new(HashMap::new()),
            numbers: Mutex::new(Numbers::default()),
            dialect: std::sync::OnceLock::new(),
            own_pid: i32::try_from(std::process::id()).unwrap_or(0),
        }
    }

    fn dialect(&self) -> Dialect {
        *self.dialect.get_or_init(|| match self.ipc.lua() {
            true => Dialect::Lua,
            false => Dialect::Dispatchers,
        })
    }

    fn layout(&self) -> Layout {
        let (Ok(clients), Ok(monitors)) = (self.ipc.json("clients"), self.ipc.json("monitors"))
        else {
            return Layout::default();
        };
        let raw = Layout::parse(&clients, &monitors, |_| Some(0));
        let mut numbers = lock(&self.numbers);
        let addresses: Vec<u64> = raw.clients.iter().map(|c| c.address).collect();
        numbers.keep(&addresses);
        // A window without a stable id and not matched yet: the toplevel list is read again.
        let unmatched = |c: &Client| c.stable.is_none() && numbers.get(c.address).is_none();
        if raw.clients.iter().any(unmatched) {
            let toplevels = polter_media::toplevel::list().unwrap_or_default();
            let named: Vec<(u64, String, String)> = raw
                .clients
                .iter()
                .map(|c| (c.address, c.app.clone(), c.title.clone()))
                .collect();
            numbers.learn(&named, &toplevels);
        }
        Layout::parse(&clients, &monitors, |c| match &c.stable {
            Some(identifier) => Some(polter_media::toplevel::id_of(identifier)),
            None => numbers.get(c.address),
        })
    }

    fn info(&self, layout: &Layout, client: &Client) -> WindowInfo {
        WindowInfo {
            id: client.id,
            pid: client.pid,
            app: client.app.clone(),
            title: client.title.clone(),
            frame: client.frame,
            display: layout.display_of(client),
            on_screen: client.visible,
        }
    }

    fn is_own(&self, client: &Client) -> bool {
        self.own_pid != 0 && client.pid == self.own_pid
    }

    fn frame_of(&self, id: u32) -> Option<Rect> {
        self.layout().client(id).map(|c| c.frame)
    }

    /// The width of the border Hyprland draws around windows.
    fn border(&self) -> f64 {
        self.ipc
            .json("getoption general:border_size")
            .ok()
            .and_then(|v| v.as_object()?.int("int"))
            .map_or(0.0, |b| b.max(0) as f64)
    }

    /// The window focused now, when there is one.
    fn active(&self) -> Option<u64> {
        let reply = self.ipc.json("activewindow").ok()?;
        parse_address(reply.as_object()?.str("address")?)
    }

    /// Waits for Hyprland to change a window that was at `before`: until it is at `target`, or
    /// has stopped changing, or the wait is over. Its frame then.
    fn settle(&self, id: u32, before: Rect, target: Option<Rect>) -> Option<Rect> {
        let deadline = Instant::now() + SETTLE_LIMIT;
        let mut last = before;
        let mut steady = 0;
        loop {
            std::thread::sleep(SETTLE_PAUSE);
            let now = self.frame_of(id)?;
            if target.is_some_and(|t| same_frame(&now, &t)) {
                return Some(now);
            }
            if same_frame(&now, &last) {
                if !same_frame(&now, &before) {
                    steady += 1;
                }
            } else {
                steady = 0;
            }
            last = now;
            if steady >= 3 || Instant::now() >= deadline {
                return Some(now);
            }
        }
    }

    fn place(&self, client: &Client, frame: Rect) -> Option<()> {
        for command in place_commands(self.dialect(), client.address, frame) {
            self.ipc.run(&command).ok()?;
        }
        Some(())
    }

    /// Puts a window this host made floating back in the tiling.
    fn tile_again(&self, client: &Client) -> Option<Rect> {
        self.ipc
            .run(&float_command(self.dialect(), client.address, false))
            .ok()?;
        lock(&self.tiled).remove(&client.id);
        self.settle(client.id, client.frame, None)
    }
}

impl WindowSystem for HyprWindows {
    fn list(&self) -> Vec<WindowInfo> {
        let layout = self.layout();
        layout
            .clients
            .iter()
            .filter(|c| {
                c.visible
                    && !self.is_own(c)
                    && !c.app.is_empty()
                    && c.frame.width >= SMALLEST_LISTED
                    && c.frame.height >= SMALLEST_LISTED
            })
            .map(|c| self.info(&layout, c))
            .collect()
    }

    fn window(&self, id: u32) -> Option<WindowInfo> {
        let layout = self.layout();
        let client = layout.client(id)?;
        Some(self.info(&layout, client))
    }

    fn visible_area(&self, display: u32) -> Option<Rect> {
        self.layout().screen(display).map(|m| m.usable)
    }

    /// The display's usable area less the border Hyprland draws around the window.
    fn fit_area(&self, window: &WindowInfo) -> Option<Rect> {
        let area = self.visible_area(window.display)?;
        let border = self.border();
        let fitted = Rect::new(
            area.x + border,
            area.y + border,
            area.width - 2.0 * border,
            area.height - 2.0 * border,
        );
        (fitted.width > 0.0 && fitted.height > 0.0).then_some(fitted)
    }

    fn display_bounds(&self, display: u32) -> Option<Rect> {
        self.layout().screen(display).map(|m| m.bounds)
    }

    /// Pixels per layout point: the monitor's scale.
    fn display_scale(&self, display: u32) -> Option<f64> {
        self.layout().screen(display).map(|m| m.scale)
    }

    fn can_arrange(&self) -> bool {
        true
    }

    fn is_full_screen(&self, window: &WindowInfo) -> bool {
        self.layout()
            .client(window.id)
            .is_some_and(|c| c.fullscreen)
    }

    fn set_frame(&self, window: &WindowInfo, frame: Rect) -> Option<Rect> {
        let layout = self.layout();
        let mut client = layout.client(window.id)?.clone();
        if client.fullscreen {
            return None;
        }
        // Its tiled size asked for again (a restore): back into the tiling.
        let tiled = lock(&self.tiled).get(&client.id).copied();
        if let Some(tiled) = tiled {
            let back = (frame.width - tiled.width).abs() <= TILED_SLOP
                && (frame.height - tiled.height).abs() <= TILED_SLOP;
            if back && client.floating {
                return self.tile_again(&client);
            }
        }
        if !client.floating {
            self.ipc
                .run(&float_command(self.dialect(), client.address, true))
                .ok()?;
            lock(&self.tiled).entry(client.id).or_insert(client.frame);
            client.frame = self.settle(client.id, client.frame, None)?;
        }
        self.place(&client, frame)?;
        let mut after = self.settle(client.id, client.frame, Some(frame))?;
        // A size the window was still busy taking may have come after the one asked for:
        // asked once more.
        if !same_frame(&after, &frame) {
            self.place(&client, frame)?;
            after = self.settle(client.id, after, Some(frame))?;
        }
        // Unchanged is an answer too: a terminal may keep to its character cells.
        Some(after)
    }

    fn front_window(&self) -> Option<(u32, i32, Rect)> {
        let address = self.active()?;
        let layout = self.layout();
        let client = layout
            .clients
            .iter()
            .find(|c| c.address == address)
            .filter(|c| !self.is_own(c))?;
        Some((client.id, client.pid, client.frame))
    }

    fn raise(&self, window: &WindowInfo) -> bool {
        let layout = self.layout();
        let Some(client) = layout.client(window.id) else {
            return false;
        };
        self.ipc
            .run(&focus_command(self.dialect(), client.address))
            .is_ok()
    }

    /// The focused window is this one or another of its process.
    fn is_active(&self, window: &WindowInfo) -> bool {
        let Some(address) = self.active() else {
            return false;
        };
        let layout = self.layout();
        layout
            .clients
            .iter()
            .find(|c| c.address == address)
            .is_some_and(|f| f.id == window.id || (f.pid != 0 && f.pid == window.pid))
    }

    /// On a workspace not shown, a special workspace hidden, or behind another in its group.
    fn is_set_aside(&self, window: &WindowInfo) -> bool {
        self.layout().client(window.id).is_some_and(|c| !c.visible)
    }

    /// Its workspace; none for a special one.
    fn spaces(&self, window: &WindowInfo) -> Option<Vec<u64>> {
        let workspace = self.layout().client(window.id)?.workspace;
        Some(vec![u64::try_from(workspace).ok().filter(|w| *w > 0)?])
    }

    fn app_id(&self, window: &WindowInfo) -> Option<String> {
        let layout = self.layout();
        let app = &layout.client(window.id)?.app;
        (!app.is_empty()).then(|| app.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// `hyprctl -j clients` and `hyprctl -j monitors` of a headless Hyprland with a bar of 30
    /// points at the top: a tiled foot focused, a floating one, one on workspace 2, one in a
    /// group behind another, one on the special workspace, one unmapped.
    const CLIENTS: &str = r#"[
      {"address": "0x5581a0c0d0e0", "mapped": true, "hidden": false, "at": [5, 35], "size": [630, 760],
       "workspace": {"id": 1, "name": "1"}, "floating": false, "pseudo": false, "monitor": 0,
       "class": "foot", "title": "second", "initialClass": "foot", "initialTitle": "foot",
       "pid": 70, "xwayland": false, "pinned": false, "fullscreen": 0, "fullscreenClient": 0,
       "grouped": [], "tags": [], "swallowing": "0x0", "focusHistoryID": 0},
      {"address": "0x5581a0c0f000", "mapped": true, "hidden": false, "at": [290, 153], "size": [696, 494],
       "workspace": {"id": 1, "name": "1"}, "floating": true, "monitor": 0,
       "class": "", "initialClass": "XTerm", "title": "first",
       "pid": 24, "fullscreen": false, "focusHistoryID": 1},
      {"address": "0x5581a0c11000", "mapped": true, "hidden": false, "at": [645, 35], "size": [630, 760],
       "workspace": {"id": 1, "name": "1"}, "floating": false, "monitor": 0,
       "class": "foot", "title": "third", "pid": 71, "fullscreen": 0, "focusHistoryID": 2},
      {"address": "0x5581a0c12000", "mapped": true, "hidden": false, "at": [0, 0], "size": [1280, 800],
       "workspace": {"id": 2, "name": "2"}, "floating": false, "monitor": 0,
       "class": "foot", "title": "away", "pid": 90, "fullscreen": 2, "focusHistoryID": 3},
      {"address": "0x5581a0c13000", "mapped": true, "hidden": true, "at": [645, 35], "size": [630, 760],
       "workspace": {"id": 1, "name": "1"}, "floating": false, "monitor": 0,
       "class": "foot", "title": "tab", "pid": 72, "fullscreen": 0, "focusHistoryID": 4},
      {"address": "0x5581a0c14000", "mapped": true, "hidden": false, "at": [100, 100], "size": [400, 300],
       "workspace": {"id": -98, "name": "special:magic"}, "floating": true, "monitor": 0,
       "class": "notes", "title": "Notes", "pid": 77, "fullscreen": 0, "focusHistoryID": 5},
      {"address": "0x5581a0c15000", "mapped": false, "hidden": true, "at": [0, 0], "size": [0, 0],
       "workspace": {"id": -1, "name": ""}, "floating": false, "monitor": -1,
       "class": "", "title": "", "pid": 99, "fullscreen": 0, "focusHistoryID": -1}
    ]"#;

    const MONITORS: &str = r#"[
      {"id": 0, "name": "HEADLESS-2", "description": "Headless monitor", "width": 2560, "height": 1600,
       "refreshRate": 60.0, "x": 0, "y": 0, "activeWorkspace": {"id": 1, "name": "1"},
       "specialWorkspace": {"id": 0, "name": ""}, "reserved": [0, 30, 0, 0], "scale": 2.0,
       "transform": 0, "focused": true, "dpmsStatus": true, "disabled": false},
      {"id": 1, "name": "POLTER-ROOM", "width": 800, "height": 1600, "x": 1280, "y": 0,
       "activeWorkspace": {"id": 3, "name": "3"}, "specialWorkspace": {"id": 0, "name": ""},
       "reserved": [0, 0, 0, 0], "scale": 1.0, "transform": 1, "focused": false, "disabled": false},
      {"id": 2, "name": "GONE-1", "width": 800, "height": 600, "x": 0, "y": 0,
       "activeWorkspace": {"id": 0, "name": ""}, "specialWorkspace": {"id": 0, "name": ""},
       "reserved": [0, 0, 0, 0], "scale": 1.0, "disabled": true}
    ]"#;

    fn json(text: &str) -> Value {
        polter_json::parse(text.as_bytes()).unwrap()
    }

    /// Numbered by address, every window known.
    fn layout() -> Layout {
        Layout::parse(&json(CLIENTS), &json(MONITORS), |c| Some(c.address as u32))
    }

    fn by_title<'a>(layout: &'a Layout, title: &str) -> &'a Client {
        layout.clients.iter().find(|c| c.title == title).unwrap()
    }

    #[test]
    fn clients_give_windows_front_to_back_with_their_frames() {
        let layout = layout();
        let titles: Vec<&str> = layout.clients.iter().map(|c| c.title.as_str()).collect();
        // Shown ones first: floating over tiled, then by focus; then the set aside ones.
        assert_eq!(
            titles,
            ["first", "second", "third", "away", "Notes", "tab"],
            "the unmapped window is left out"
        );
        let first = by_title(&layout, "first");
        assert_eq!(
            first.app, "XTerm",
            "an empty class falls back to the first one"
        );
        assert_eq!(first.frame, Rect::new(290.0, 153.0, 696.0, 494.0));
        assert_eq!(first.address, 0x5581_a0c0_f000);
        assert!(first.floating && first.visible && !first.fullscreen);
        let second = by_title(&layout, "second");
        assert_eq!(second.recency, 0);
        assert!(!second.floating && second.visible);
        let away = by_title(&layout, "away");
        assert!(away.fullscreen && !away.visible);
        assert_eq!(away.workspace, 2);
        assert!(
            !by_title(&layout, "tab").visible,
            "behind another in its group"
        );
        assert!(
            !by_title(&layout, "Notes").visible,
            "on a special workspace not shown"
        );
    }

    #[test]
    fn monitors_give_logical_bounds_usable_areas_and_scales() {
        let layout = layout();
        assert_eq!(
            layout.monitors.len(),
            2,
            "disabled monitors are not displays"
        );
        let main = layout
            .screen(polter_desktop::output_id("HEADLESS-2"))
            .unwrap();
        assert_eq!(main.bounds, Rect::new(0.0, 0.0, 1280.0, 800.0));
        assert_eq!(main.usable, Rect::new(0.0, 30.0, 1280.0, 770.0));
        assert_eq!(main.scale, 2.0);
        let room = layout
            .screen(polter_desktop::output_id("POLTER-ROOM"))
            .unwrap();
        assert_eq!(room.bounds, Rect::new(1280.0, 0.0, 1600.0, 800.0), "turned");
        assert_eq!(
            layout.display_of(by_title(&layout, "Notes")),
            polter_desktop::output_id("HEADLESS-2")
        );
    }

    #[test]
    fn a_special_workspace_shown_shows_its_windows() {
        let monitors = MONITORS.replace(
            r#""specialWorkspace": {"id": 0, "name": ""}, "reserved": [0, 30, 0, 0]"#,
            r#""specialWorkspace": {"id": -98, "name": "special:magic"}, "reserved": [0, 30, 0, 0]"#,
        );
        let layout = Layout::parse(&json(CLIENTS), &json(&monitors), |c| Some(c.address as u32));
        assert!(by_title(&layout, "Notes").visible);
    }

    #[test]
    fn identifiers_carry_the_window_address() {
        assert_eq!(
            identifier_address("6f2a4b10->00005581a0c0d0e0"),
            Some(0x5581_a0c0_d0e0)
        );
        assert_eq!(identifier_address("6f2a4b10"), None);
        assert_eq!(parse_address("0x5581a0c0d0e0"), Some(0x5581_a0c0_d0e0));
        assert_eq!(parse_address("0x0"), None);
    }

    fn toplevel(identifier: &str, app: &str, title: &str) -> polter_media::toplevel::Toplevel {
        polter_media::toplevel::Toplevel {
            id: polter_media::toplevel::id_of(identifier),
            identifier: identifier.into(),
            title: title.into(),
            app_id: app.into(),
            activated: None,
        }
    }

    #[test]
    fn clients_are_matched_to_toplevels_by_address_else_by_name_in_order() {
        let clients = vec![
            (0x10, "foot".to_string(), "same".to_string()),
            (0x20, "foot".to_string(), "same".to_string()),
            (0x30, "foot".to_string(), "other".to_string()),
        ];
        // By address: the order of the lists does not matter.
        let mut numbers = Numbers::default();
        numbers.learn(
            &clients,
            &[
                toplevel("aa->0000000000000020", "foot", "same"),
                toplevel("bb->0000000000000010", "foot", "same"),
            ],
        );
        assert_eq!(
            numbers.get(0x20),
            Some(polter_media::toplevel::id_of("aa->0000000000000020"))
        );
        assert_eq!(
            numbers.get(0x10),
            Some(polter_media::toplevel::id_of("bb->0000000000000010"))
        );
        assert_eq!(numbers.get(0x30), None);
        // By class and title, in the order both lists give.
        let mut numbers = Numbers::default();
        numbers.learn(
            &clients,
            &[
                toplevel("x", "foot", "other"),
                toplevel("y", "foot", "same"),
                toplevel("z", "foot", "same"),
            ],
        );
        assert_eq!(numbers.get(0x10), Some(polter_media::toplevel::id_of("y")));
        assert_eq!(numbers.get(0x20), Some(polter_media::toplevel::id_of("z")));
        assert_eq!(numbers.get(0x30), Some(polter_media::toplevel::id_of("x")));
        numbers.keep(&[0x30]);
        assert_eq!(numbers.get(0x10), None);
    }

    #[test]
    fn a_frame_is_asked_for_by_size_then_place() {
        let frame = Rect::new(292.0, 153.4, 400.0, 600.0);
        assert_eq!(
            place_commands(Dialect::Dispatchers, 0x5581a0c0d0e0, frame),
            [
                "dispatch resizewindowpixel exact 400 600,address:0x5581a0c0d0e0".to_string(),
                "dispatch movewindowpixel exact 292 153,address:0x5581a0c0d0e0".to_string(),
            ]
        );
        assert_eq!(
            place_commands(Dialect::Lua, 0x5581a0c0d0e0, frame),
            [
                r#"dispatch hl.dsp.window.resize({x = 400, y = 600, window = "address:0x5581a0c0d0e0"})"#
                    .to_string(),
                r#"dispatch hl.dsp.window.move({x = 292, y = 153, window = "address:0x5581a0c0d0e0"})"#
                    .to_string(),
            ]
        );
    }

    #[test]
    fn windows_are_floated_tiled_and_focused_in_either_dialect() {
        assert_eq!(
            float_command(Dialect::Dispatchers, 0xab, true),
            "dispatch setfloating address:0xab"
        );
        assert_eq!(
            float_command(Dialect::Dispatchers, 0xab, false),
            "dispatch settiled address:0xab"
        );
        assert_eq!(
            float_command(Dialect::Lua, 0xab, false),
            r#"dispatch hl.dsp.window.float({action = "disable", window = "address:0xab"})"#
        );
        assert_eq!(
            focus_command(Dialect::Dispatchers, 0xab),
            "dispatch focuswindow address:0xab"
        );
        assert_eq!(
            focus_command(Dialect::Lua, 0xab),
            r#"dispatch hl.dsp.focus({window = "address:0xab"})"#
        );
    }

    /// A client and monitor as Hyprland 0.57 writes them: a stable id, workspace addresses,
    /// a special workspace without a number.
    #[test]
    fn newer_replies_carry_the_stable_id_and_workspace_names() {
        let clients = r#"[{
            "address": "0x55d0c3a1b2c0", "mapped": true, "hidden": false, "visible": true,
            "acceptsInput": true, "at": [10, 40], "size": [800, 600],
            "workspace": {"address": "special:term", "type": "special", "name": "special:term"},
            "floating": true, "monitor": 0, "class": "foot", "title": "t",
            "initialClass": "foot", "initialTitle": "foot", "pid": 41, "xwayland": false,
            "pinned": false, "pinFullscreened": false, "fullscreen": 0, "fullscreenClient": 0,
            "grouped": [], "tags": [], "swallowing": "0x0", "focusHistoryID": 0,
            "stableId": "1f"}]"#;
        let monitors = r#"[{"id": 0, "name": "HEADLESS-1", "width": 1280, "height": 800,
            "x": 0, "y": 0,
            "activeWorkspace": {"address": "1", "id": 1, "type": "numbered", "name": "1"},
            "specialWorkspace": {"address": "special:term", "type": "special", "name": "special:term"},
            "reserved": [0, 0, 0, 0], "scale": 1, "transform": 0, "focused": true,
            "disabled": false}]"#;
        let layout = Layout::parse(&json(clients), &json(monitors), |c| {
            c.stable.as_deref().map(polter_media::toplevel::id_of)
        });
        let client = &layout.clients[0];
        assert_eq!(client.id, polter_media::toplevel::id_of("1f"));
        assert_eq!(client.workspace, 0, "a special workspace has no number");
        assert!(client.visible, "its special workspace is shown");
        assert_eq!(client.frame, Rect::new(10.0, 40.0, 800.0, 600.0));
    }

    /// A stand-in Hyprland: two foot windows tiled side by side under a bar of 30 points, the
    /// second focused; it carries out the commands of `lua`'s dialect and records them.
    struct FakeHyprland {
        lua: bool,
        /// Address, frame, floating.
        windows: Mutex<Vec<(u64, Rect, bool)>>,
        active: Mutex<u64>,
        commands: Mutex<Vec<String>>,
    }

    const TILED: Rect = Rect {
        x: 5.0,
        y: 35.0,
        width: 630.0,
        height: 760.0,
    };

    impl FakeHyprland {
        fn new(lua: bool) -> FakeHyprland {
            FakeHyprland {
                lua,
                windows: Mutex::new(vec![
                    (0xa1, TILED, false),
                    (0xb2, Rect::new(645.0, 35.0, 630.0, 760.0), false),
                ]),
                active: Mutex::new(0xb2),
                commands: Mutex::new(Vec::new()),
            }
        }

        /// The numbers after `key` in a command (`x = 1, y = 2` or `exact 1 2`).
        fn numbers(command: &str, lua: bool) -> (f64, f64) {
            let n = |t: &str| {
                t.trim_matches(|c: char| !c.is_ascii_digit())
                    .parse()
                    .unwrap()
            };
            if lua {
                let x = command
                    .split("x = ")
                    .nth(1)
                    .unwrap()
                    .split(',')
                    .next()
                    .unwrap();
                let y = command
                    .split("y = ")
                    .nth(1)
                    .unwrap()
                    .split(',')
                    .next()
                    .unwrap();
                (n(x), n(y))
            } else {
                let rest = command.split("exact ").nth(1).unwrap();
                let mut parts = rest.split([' ', ',']);
                (n(parts.next().unwrap()), n(parts.next().unwrap()))
            }
        }
    }

    impl Ipc for FakeHyprland {
        fn json(&self, request: &str) -> Result<Value, String> {
            let text = match request {
                "clients" => {
                    let rows: Vec<String> = lock(&self.windows)
                        .iter()
                        .enumerate()
                        .map(|(i, (address, f, floating))| {
                            format!(
                                r#"{{"address": "0x{address:x}", "mapped": true, "hidden": false,
                                "at": [{}, {}], "size": [{}, {}], "floating": {floating},
                                "workspace": {{"id": 1, "name": "1"}}, "monitor": 0,
                                "class": "foot", "title": "w{i}", "pid": {}, "fullscreen": 0,
                                "focusHistoryID": {}, "stableId": "{address:x}"}}"#,
                                f.x,
                                f.y,
                                f.width,
                                f.height,
                                100 + i,
                                usize::from(*address != *lock(&self.active)),
                            )
                        })
                        .collect();
                    format!("[{}]", rows.join(","))
                }
                "monitors" => MONITORS.to_string(),
                "activewindow" => format!(r#"{{"address": "0x{:x}"}}"#, *lock(&self.active)),
                "getoption general:border_size" => {
                    r#"{"option": "general:border_size", "int": 2}"#.into()
                }
                _ => return Err("unknown request".into()),
            };
            Ok(polter_json::parse(text.as_bytes()).unwrap())
        }

        fn run(&self, command: &str) -> Result<(), String> {
            lock(&self.commands).push(command.to_string());
            let address = u64::from_str_radix(
                command
                    .split("address:0x")
                    .nth(1)
                    .ok_or("no window")?
                    .trim_end_matches(|c: char| !c.is_ascii_hexdigit()),
                16,
            )
            .unwrap();
            if command.contains("focus") {
                *lock(&self.active) = address;
                return Ok(());
            }
            let mut windows = lock(&self.windows);
            let window = windows.iter_mut().find(|w| w.0 == address).ok_or("gone")?;
            let lua = self.lua;
            if command.contains("setfloating") || command.contains(r#"action = "enable""#) {
                *window = (address, Rect::new(320.0, 200.0, 640.0, 400.0), true);
            } else if command.contains("settiled") || command.contains(r#"action = "disable""#) {
                *window = (address, TILED, false);
            } else if command.contains("resize") {
                let (w, h) = Self::numbers(command, lua);
                window.1.width = w;
                window.1.height = h;
            } else if command.contains("move") {
                let (x, y) = Self::numbers(command, lua);
                window.1.x = x;
                window.1.y = y;
            } else {
                return Err("unknown dispatcher".into());
            }
            assert_eq!(command.starts_with("dispatch hl."), lua, "{command}");
            Ok(())
        }

        fn lua(&self) -> bool {
            self.lua
        }
    }

    #[test]
    fn windows_are_fitted_restored_and_raised_through_either_dialect() {
        for lua in [false, true] {
            let fake = Arc::new(FakeHyprland::new(lua));
            struct Shared(Arc<FakeHyprland>);
            impl Ipc for Shared {
                fn json(&self, request: &str) -> Result<Value, String> {
                    self.0.json(request)
                }
                fn run(&self, command: &str) -> Result<(), String> {
                    self.0.run(command)
                }
                fn lua(&self) -> bool {
                    self.0.lua()
                }
            }
            let system = HyprWindows::over(Box::new(Shared(fake.clone())));
            let listed = system.list();
            let titles: Vec<&str> = listed.iter().map(|w| w.title.as_str()).collect();
            assert_eq!(titles, ["w1", "w0"], "the focused one first");
            let shared = listed[1].clone();
            assert_eq!(shared.id, polter_media::toplevel::id_of("a1"));
            assert_eq!(shared.frame, TILED);
            assert!(system.can_arrange() && !system.is_full_screen(&shared));
            assert_eq!(system.spaces(&shared), Some(vec![1]));
            assert_eq!(system.app_id(&shared).as_deref(), Some("foot"));
            // The usable area less the border on each side.
            assert_eq!(
                system.fit_area(&shared),
                Some(Rect::new(2.0, 32.0, 1276.0, 766.0))
            );

            // Fitted: floated, then sized and placed.
            let fitted = Rect::new(100.0, 50.0, 420.0, 560.0);
            assert_eq!(system.set_frame(&shared, fitted), Some(fitted));
            assert_eq!(lock(&fake.windows)[0], (0xa1, fitted, true));
            let commands = lock(&fake.commands).clone();
            assert_eq!(commands[0], float_command(system.dialect(), 0xa1, true));
            assert_eq!(
                commands[1..3],
                place_commands(system.dialect(), 0xa1, fitted)
            );
            // Moved while floating: no second float.
            let moved = Rect::new(200.0, 60.0, 420.0, 560.0);
            assert_eq!(system.set_frame(&shared, moved), Some(moved));
            assert!(!lock(&fake.commands)[3..]
                .iter()
                .any(|c| c.contains("float")));

            // Raised: focused, in front, active.
            assert!(!system.is_active(&shared));
            assert!(system.raise(&shared));
            assert!(system.is_active(&shared));
            assert_eq!(system.front_window(), Some((shared.id, 100, moved)));

            // Its tiled size asked again: back in the tiling.
            let back = system.set_frame(&shared, TILED);
            assert_eq!(back, Some(TILED));
            assert_eq!(lock(&fake.windows)[0], (0xa1, TILED, false));
            let last = lock(&fake.commands).last().cloned().unwrap();
            assert_eq!(last, float_command(system.dialect(), 0xa1, false));
        }
    }

    #[test]
    fn broken_replies_give_nothing() {
        let layout = Layout::parse(&json("{}"), &json("[]"), |_| Some(1));
        assert!(layout.clients.is_empty() && layout.monitors.is_empty());
        let unnumbered = Layout::parse(&json(CLIENTS), &json(MONITORS), |_| None);
        assert!(unnumbered.clients.is_empty());
    }
}
