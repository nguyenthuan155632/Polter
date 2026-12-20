//! Tabs over AT-SPI, the Linux counterpart of the macOS Accessibility source: the shared
//! window's application on the accessibility bus (found by the window's pid: `_NET_WM_PID` on
//! X11, the `pid` of Sway's tree on Wayland), its top-level frame (by title when it has
//! several, then by place on X11 only: on Wayland apps do not know where their windows are),
//! the `page tab list` inside and its `page tab`s. Switching selects the tab through the list's `Selection` or presses it with
//! its first action.
//!
//! GTK 3 apps (GNOME Terminal, Xfce Terminal, Tilix, MATE Terminal) and GTK 4 apps always
//! join the accessibility bus. Qt apps (Konsole) join it only when accessibility is on when they
//! start: `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1` or `QT_ACCESSIBILITY=1` in their environment,
//! or `IsEnabled` / `ScreenReaderEnabled` of `org.a11y.Status` set. The host does not set
//! `IsEnabled` itself: at-spi-bus-launcher saves it in the desktop's settings for good, and
//! apps started before would not notice anyway. Konsole has its own D-Bus source for that case.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polter_portal::dbus::{Bus, Message, Value, ERROR};

use super::{lock, pick, Tab, TabList, TabRef, TabSource};
use crate::window::{Rect, WindowInfo};

/// How long one call on the accessibility bus may take.
pub const ATSPI_TIMEOUT: Duration = Duration::from_millis(500);
/// How long an app or a window without tabs is not looked at again.
pub const ATSPI_BACKOFF: Duration = Duration::from_secs(10);
/// How long looking for a window's tab list may take.
const LOOK_BUDGET: Duration = Duration::from_secs(2);
/// Deepest level and most objects looked at under a frame for its tab list.
const MOST_DEPTH: usize = 16;
const MOST_NODES: usize = 600;
/// Deepest level and most objects looked at under a tab for the title of its page.
const PAGE_DEPTH: usize = 12;
const PAGE_NODES: usize = 200;

/// The registry, which lists the apps on the accessibility bus.
const REGISTRY: &str = "org.a11y.atspi.Registry";
/// The root object of the registry and of every app.
pub const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";

/// Roles (`AtspiRole`).
pub const ROLE_DIALOG: u32 = 16;
pub const ROLE_FRAME: u32 = 23;
pub const ROLE_MENU: u32 = 33;
pub const ROLE_MENU_BAR: u32 = 34;
pub const ROLE_PAGE_TAB: u32 = 37;
pub const ROLE_PAGE_TAB_LIST: u32 = 38;
pub const ROLE_TERMINAL: u32 = 60;
pub const ROLE_TOGGLE_BUTTON: u32 = 62;
pub const ROLE_WINDOW: u32 = 69;
/// States (`AtspiStateType`), bits of the first word of `GetState`.
pub const STATE_FOCUSED: u32 = 12;
pub const STATE_SELECTED: u32 = 23;

/// One accessible object: the bus name of its app and its object path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Node {
    /// Bus name of the app.
    pub bus: String,
    /// Object path.
    pub path: String,
}

impl Node {
    fn new(bus: &str, path: &str) -> Node {
        Node {
            bus: bus.to_string(),
            path: path.to_string(),
        }
    }
}

/// One method call.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub dest: String,
    pub path: String,
    pub iface: String,
    pub member: String,
    pub body: Vec<Value>,
}

impl Call {
    pub fn new(dest: &str, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Call {
        Call {
            dest: dest.to_string(),
            path: path.to_string(),
            iface: iface.to_string(),
            member: member.to_string(),
            body,
        }
    }

    fn on(node: &Node, iface: &str, member: &str, body: Vec<Value>) -> Call {
        Call::new(&node.bus, &node.path, iface, member, body)
    }
}

/// Makes method calls on a bus.
pub trait Peer: Send + Sync {
    /// Makes `calls` together; the body of each reply in order, `None` for an error or no
    /// reply in time.
    fn calls(&self, calls: Vec<Call>) -> Vec<Option<Vec<Value>>>;
    /// Whether the connection still works.
    fn alive(&self) -> bool {
        true
    }

    /// Makes one call.
    fn call(&self, call: Call) -> Option<Vec<Value>> {
        self.calls(vec![call]).pop().flatten()
    }
}

/// A bus connection whose calls each wait at most `timeout`.
pub struct LivePeer {
    bus: Bus,
    timeout: Duration,
}

impl LivePeer {
    /// Wraps `bus`.
    pub fn new(bus: Bus, timeout: Duration) -> LivePeer {
        LivePeer { bus, timeout }
    }

    /// The session bus.
    pub fn session(timeout: Duration) -> Option<LivePeer> {
        let bus = Bus::session(Box::new(|_| {})).ok()?;
        Some(LivePeer::new(bus, timeout))
    }
}

impl Drop for LivePeer {
    fn drop(&mut self) {
        self.bus.close();
    }
}

impl Peer for LivePeer {
    fn calls(&self, calls: Vec<Call>) -> Vec<Option<Vec<Value>>> {
        let sent: Vec<_> = calls
            .into_iter()
            .map(|c| {
                let msg = Message::call(&c.dest, &c.path, &c.iface, &c.member, c.body);
                self.bus.call_async(&msg).ok()
            })
            .collect();
        let deadline = Instant::now() + self.timeout;
        sent.into_iter()
            .map(|rx| {
                let wait = deadline.saturating_duration_since(Instant::now());
                let reply = rx?.recv_timeout(wait).ok()?;
                (reply.kind != ERROR).then_some(reply.body)
            })
            .collect()
    }

    fn alive(&self) -> bool {
        !self.bus.is_closed()
    }
}

/// The address of the accessibility bus: `AT_SPI_BUS_ADDRESS`, or what `org.a11y.Bus` on the
/// session bus gives.
fn a11y_address(session: &dyn Peer) -> Option<String> {
    if let Ok(address) = std::env::var("AT_SPI_BUS_ADDRESS") {
        if !address.is_empty() {
            return Some(address);
        }
    }
    let reply = session.call(Call::new(
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
        "GetAddress",
        vec![],
    ))?;
    let address = reply.first()?.as_str()?;
    (!address.is_empty()).then(|| address.to_string())
}

/// Whether the session asks apps for accessibility (`IsEnabled` or `ScreenReaderEnabled` of
/// `org.a11y.Status`); `None` when it cannot be read.
pub fn a11y_enabled(session: &dyn Peer) -> Option<bool> {
    let get = |name: &str| {
        Call::new(
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.freedesktop.DBus.Properties",
            "Get",
            vec![Value::str("org.a11y.Status"), Value::str(name)],
        )
    };
    let replies = session.calls(vec![get("IsEnabled"), get("ScreenReaderEnabled")]);
    let on: Vec<bool> = replies
        .iter()
        .filter_map(|r| r.as_ref()?.first()?.as_bool())
        .collect();
    (!on.is_empty()).then(|| on.iter().any(|on| *on))
}

/// The objects in an `a(so)` reply.
pub fn read_nodes(value: &Value) -> Vec<Node> {
    value
        .as_array()
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let fields = item.as_struct()?;
            Some(Node::new(
                fields.first()?.as_str()?,
                fields.get(1)?.as_str()?,
            ))
        })
        .collect()
}

/// The first word of a `GetState` reply (`au`).
fn read_state(reply: &[Value]) -> Option<u32> {
    reply.first()?.as_array()?.first()?.as_u32()
}

fn bit(state: Option<u32>, bit: u32) -> bool {
    state.is_some_and(|s| s & (1 << bit) != 0)
}

/// The children of each node, in order.
fn children(bus: &dyn Peer, nodes: &[Node]) -> Vec<Option<Vec<Node>>> {
    let calls = nodes
        .iter()
        .map(|n| Call::on(n, ACCESSIBLE, "GetChildren", vec![]))
        .collect();
    bus.calls(calls)
        .into_iter()
        .map(|r| Some(read_nodes(r?.first()?)))
        .collect()
}

/// The role of each node.
fn roles(bus: &dyn Peer, nodes: &[Node]) -> Vec<Option<u32>> {
    let calls = nodes
        .iter()
        .map(|n| Call::on(n, ACCESSIBLE, "GetRole", vec![]))
        .collect();
    bus.calls(calls)
        .into_iter()
        .map(|r| r?.first()?.as_u32())
        .collect()
}

/// The name of each node.
fn names(bus: &dyn Peer, nodes: &[Node]) -> Vec<Option<String>> {
    let calls = nodes
        .iter()
        .map(|n| {
            Call::on(
                n,
                "org.freedesktop.DBus.Properties",
                "Get",
                vec![Value::str(ACCESSIBLE), Value::str("Name")],
            )
        })
        .collect();
    bus.calls(calls)
        .into_iter()
        .map(|r| Some(r?.first()?.as_str()?.to_string()))
        .collect()
}

/// The state (first word) of each node.
fn states(bus: &dyn Peer, nodes: &[Node]) -> Vec<Option<u32>> {
    let calls = nodes
        .iter()
        .map(|n| Call::on(n, ACCESSIBLE, "GetState", vec![]))
        .collect();
    bus.calls(calls)
        .into_iter()
        .map(|r| read_state(&r?))
        .collect()
}

/// The screen frame of each node.
fn extents(bus: &dyn Peer, nodes: &[Node]) -> Vec<Option<Rect>> {
    let calls = nodes
        .iter()
        .map(|n| {
            Call::on(
                n,
                "org.a11y.atspi.Component",
                "GetExtents",
                vec![Value::U32(0)],
            )
        })
        .collect();
    bus.calls(calls)
        .into_iter()
        .map(|r| {
            let r = r?;
            let f = r.first()?.as_struct()?;
            let n = |i: usize| f.get(i).and_then(Value::as_i32).map(f64::from);
            Some(Rect {
                x: n(0)?,
                y: n(1)?,
                width: n(2)?,
                height: n(3)?,
            })
        })
        .collect()
}

/// The app of process `pid` among the apps the registry lists.
pub fn app_of(bus: &dyn Peer, pid: i32) -> Option<Node> {
    let apps = children(bus, &[Node::new(REGISTRY, ROOT)]).pop()??;
    let calls = apps
        .iter()
        .map(|app| {
            Call::new(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetConnectionUnixProcessID",
                vec![Value::str(&app.bus)],
            )
        })
        .collect();
    let pids = bus.calls(calls);
    apps.into_iter()
        .zip(pids)
        .find(|(_, p)| {
            p.as_ref()
                .and_then(|p| p.first()?.as_u32())
                .is_some_and(|p| i64::from(p) == i64::from(pid))
        })
        .map(|(app, _)| app)
}

/// How well an accessible name fits an X11 title: the same, one inside the other (Qt leaves
/// the app name off), or not at all.
pub fn fit(name: &str, title: &str) -> u8 {
    let (name, title) = (name.trim(), title.trim());
    if name.is_empty() || title.is_empty() {
        0
    } else if name == title {
        3
    } else if title.contains(name) || name.contains(title) {
        2
    } else {
        0
    }
}

/// The top-level frame of `app` that is `window`: the one whose name fits the window's title
/// best, among equals the one nearest the window's frame when `places` (frames and extents are
/// both screen places), or the only frame.
pub fn frame_of(bus: &dyn Peer, app: &Node, window: &WindowInfo, places: bool) -> Option<Node> {
    let tops = children(bus, std::slice::from_ref(app)).pop()??;
    let kinds = roles(bus, &tops);
    let frames: Vec<Node> = tops
        .into_iter()
        .zip(kinds)
        .filter(|(_, role)| matches!(role, Some(ROLE_FRAME | ROLE_WINDOW | ROLE_DIALOG)))
        .map(|(node, _)| node)
        .collect();
    if frames.len() == 1 {
        return frames.into_iter().next();
    }
    let fits: Vec<u8> = names(bus, &frames)
        .into_iter()
        .map(|name| fit(name.as_deref().unwrap_or_default(), &window.title))
        .collect();
    let best = fits.iter().copied().max().filter(|best| *best > 0)?;
    let mut alike: Vec<Node> = frames
        .into_iter()
        .zip(fits)
        .filter(|(_, f)| *f == best)
        .map(|(node, _)| node)
        .collect();
    if alike.len() == 1 || !places {
        return (alike.len() == 1).then(|| alike.pop()).flatten();
    }
    let distance = |r: &Rect| {
        let w = &window.frame;
        (r.x - w.x).abs()
            + (r.y - w.y).abs()
            + (r.width - w.width).abs()
            + (r.height - w.height).abs()
    };
    let places = extents(bus, &alike);
    alike
        .into_iter()
        .zip(places)
        .filter_map(|(node, place)| Some((distance(&place?), node)))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, node)| node)
}

/// The first `page tab list` under `frame`, level by level, without looking into menus;
/// gives up below [`MOST_DEPTH`] levels, after [`MOST_NODES`] objects or at `deadline`.
pub fn tab_list_in(bus: &dyn Peer, frame: &Node, deadline: Instant) -> Option<Node> {
    let mut level = vec![frame.clone()];
    let mut seen = 0;
    for _ in 0..MOST_DEPTH {
        if level.is_empty() || seen >= MOST_NODES || Instant::now() >= deadline {
            return None;
        }
        let kinds = roles(bus, &level);
        if let Some(at) = kinds.iter().position(|r| *r == Some(ROLE_PAGE_TAB_LIST)) {
            return Some(level.swap_remove(at));
        }
        let open: Vec<Node> = level
            .into_iter()
            .zip(kinds)
            .filter(|(_, role)| role.is_some_and(|r| r != ROLE_MENU_BAR && r != ROLE_MENU))
            .map(|(node, _)| node)
            .collect();
        level = children(bus, &open)
            .into_iter()
            .flatten()
            .flatten()
            .take(MOST_NODES - seen)
            .collect();
        seen += level.len();
    }
    None
}

/// A tab with its object and its place among its list's children (scroll buttons may sit
/// between tabs).
#[derive(Debug, Clone, PartialEq)]
pub struct TabAt {
    pub tab: Tab,
    pub node: Node,
    pub child: i32,
}

/// The tabs of a tab list. The selected one has the `selected` state; Qt marks the current
/// tab `focused` instead, which counts when no tab is `selected` and one is `focused`.
pub fn read_tab_list(bus: &dyn Peer, list: &Node) -> Option<Vec<TabAt>> {
    let all = children(bus, std::slice::from_ref(list)).pop()??;
    let kinds = roles(bus, &all);
    let tabs: Vec<(Node, i32)> = all
        .into_iter()
        .zip(kinds)
        .enumerate()
        .filter(|(_, (_, role))| *role == Some(ROLE_PAGE_TAB))
        .filter_map(|(at, (node, _))| Some((node, i32::try_from(at).ok()?)))
        .collect();
    if tabs.is_empty() {
        return None;
    }
    let nodes: Vec<Node> = tabs.iter().map(|(n, _)| n.clone()).collect();
    let titles = names(bus, &nodes);
    let flags = states(bus, &nodes);
    let any_selected = flags.iter().any(|s| bit(*s, STATE_SELECTED));
    let focused = flags.iter().filter(|s| bit(**s, STATE_FOCUSED)).count();
    let shown = |s: Option<u32>| match any_selected {
        true => bit(s, STATE_SELECTED),
        false => focused == 1 && bit(s, STATE_FOCUSED),
    };
    Some(
        tabs.into_iter()
            .zip(titles.into_iter().zip(flags))
            .enumerate()
            .map(|(place, ((node, child), (title, state)))| {
                let tab = Tab {
                    id: place.to_string(),
                    title: title.unwrap_or_default(),
                    selected: shown(state),
                };
                TabAt { tab, node, child }
            })
            .collect(),
    )
}

/// A terminal title bar's label without the terminal number Tilix puts first (`1: title`).
pub fn without_number(label: &str) -> &str {
    match label.split_once(": ") {
        Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => label,
    }
}

/// The title of a tab whose button has no name, from the page it shows. Tilix hides its tabs
/// and names a session after its active terminal, whose title bar (a toggle button reading
/// `<n>: <title>`) sits in the page: the title bar of the focused terminal, else the first one.
/// Gives up below [`PAGE_DEPTH`] levels, after [`PAGE_NODES`] objects or at `deadline`.
pub fn page_title(bus: &dyn Peer, tab: &Node, deadline: Instant) -> Option<String> {
    let mut level = vec![tab.clone()];
    let (mut bars, mut terminals) = (Vec::new(), Vec::new());
    let mut seen = 0;
    for _ in 0..PAGE_DEPTH {
        if level.is_empty() || seen >= PAGE_NODES || Instant::now() >= deadline {
            break;
        }
        let kinds = roles(bus, &level);
        for (node, role) in level.iter().zip(&kinds) {
            match role {
                Some(ROLE_TOGGLE_BUTTON) => bars.push(node.clone()),
                Some(ROLE_TERMINAL) => terminals.push(node.clone()),
                _ => {}
            }
        }
        let open: Vec<Node> = level
            .into_iter()
            .zip(kinds)
            .filter(|(_, role)| {
                role.is_some_and(|r| !matches!(r, ROLE_TERMINAL | ROLE_MENU | ROLE_MENU_BAR))
            })
            .map(|(node, _)| node)
            .collect();
        level = children(bus, &open)
            .into_iter()
            .flatten()
            .flatten()
            .take(PAGE_NODES - seen)
            .collect();
        seen += level.len();
    }
    let titled: Vec<String> = names(bus, &bars)
        .into_iter()
        .flatten()
        .filter(|name| without_number(name) != name.as_str())
        .collect();
    let focused = states(bus, &terminals)
        .into_iter()
        .position(|state| bit(state, STATE_FOCUSED));
    let at = focused.filter(|at| *at < titled.len()).unwrap_or(0);
    titled.get(at).map(|name| without_number(name).to_string())
}

/// The session name in Tilix's window title `title` made from the user's `app-title`
/// setting `format` (`${appName}: ${sessionName}` by default), for the shown session, whose
/// number of `count` is `number`. Tilix keeps a name given with "Name…" in no accessible
/// object while its sidebar is closed, but puts it in the window title when the format has
/// `${sessionName}`. `None` when the format has no `${sessionName}`, or other variables
/// around it (the terminal's), or the title does not fit it.
pub fn session_name_in_title(
    format: &str,
    title: &str,
    number: usize,
    count: usize,
) -> Option<String> {
    const NAME: &str = "${sessionName}";
    let (before, after) = format.split_once(NAME)?;
    let known = |part: &str| -> Option<String> {
        let part = part
            .replace("${appName}", "Tilix")
            .replace("${sessionNumber}", &number.to_string())
            .replace("${sessionCount}", &count.to_string());
        (!part.contains("${")).then_some(part)
    };
    let (before, after) = (known(before)?, known(after)?);
    let name = title.strip_prefix(&before)?.strip_suffix(&after)?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Tilix's `app-title` setting, as `gsettings` gives it (`'…'`).
#[cfg(target_os = "linux")]
fn tilix_title_format() -> Option<String> {
    let out = std::process::Command::new("gsettings")
        .args(["get", "com.gexperts.Tilix.Settings", "app-title"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    gvariant_string(String::from_utf8_lossy(&out.stdout).trim())
}

#[cfg(not(target_os = "linux"))]
fn tilix_title_format() -> Option<String> {
    None
}

/// A GVariant string in text form (`'it\'s'` or `"it's"`).
pub fn gvariant_string(text: &str) -> Option<String> {
    let quote = text.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let inner = text.strip_prefix(quote)?.strip_suffix(quote)?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' { chars.next()? } else { c });
    }
    Some(out)
}

/// How long Tilix's title format is kept before it is read again.
const TITLE_FORMAT_KEPT: Duration = Duration::from_secs(30);

/// Gives Tilix's title format.
pub type TitleFormat = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// The title format last read, and when.
type KeptFormat = Mutex<Option<(Instant, Option<String>)>>;

/// Shows a tab: the list selects its child `child`, or else the tab is pressed (its first
/// action).
pub fn select_tab(bus: &dyn Peer, list: &Node, tab: &Node, child: i32) -> bool {
    let yes = |r: Option<Vec<Value>>| r.and_then(|r| r.first()?.as_bool()) == Some(true);
    let selection = Call::on(
        list,
        "org.a11y.atspi.Selection",
        "SelectChild",
        vec![Value::I32(child)],
    );
    yes(bus.call(selection))
        || yes(bus.call(Call::on(
            tab,
            "org.a11y.atspi.Action",
            "DoAction",
            vec![Value::I32(0)],
        )))
}

/// Where a window's tab list was found.
#[derive(Clone)]
struct Found {
    pid: i32,
    list: Node,
}

/// How a source reaches its bus.
pub type Connect = Box<dyn Fn() -> Option<Arc<dyn Peer>> + Send + Sync>;

/// A bus connection made when first needed, and again after it closed (not more often than
/// [`ATSPI_BACKOFF`]).
pub struct Link {
    connect: Connect,
    held: Mutex<Option<(Arc<dyn Peer>, Instant)>>,
}

impl Link {
    /// Not connected yet.
    pub fn new(connect: Connect) -> Link {
        Link {
            connect,
            held: Mutex::new(None),
        }
    }

    /// The connection; `None` while there is none.
    pub fn get(&self) -> Option<Arc<dyn Peer>> {
        let mut held = lock(&self.held);
        if let Some((bus, tried)) = &*held {
            if bus.alive() {
                return Some(bus.clone());
            }
            if tried.elapsed() < ATSPI_BACKOFF {
                return None;
            }
        }
        let bus = (self.connect)();
        let kept = bus.clone().unwrap_or_else(|| Arc::new(Dead));
        *held = Some((kept, Instant::now()));
        bus
    }
}

/// Tabs of any app on the accessibility bus.
pub struct AtspiTabs {
    link: Link,
    /// Window frames are screen places, as AT-SPI extents are (X11).
    places: bool,
    /// Tabs without a name are named from their page ([`page_title`]).
    pages: bool,
    /// Tilix's window title format, for the shown session's name, with when it was read.
    title_format: Option<(TitleFormat, KeptFormat)>,
    /// Window -> its tab list, or when one was last looked for in vain.
    found: Mutex<HashMap<u32, Result<Found, Instant>>>,
}

impl Default for AtspiTabs {
    fn default() -> Self {
        Self::new()
    }
}

impl AtspiTabs {
    /// Over the accessibility bus of this session.
    pub fn new() -> AtspiTabs {
        AtspiTabs::over(Box::new(|| {
            let session = LivePeer::session(ATSPI_TIMEOUT)?;
            let address = a11y_address(&session)?;
            let bus = Bus::connect(&address, Box::new(|_| {})).ok()?;
            Some(Arc::new(LivePeer::new(bus, ATSPI_TIMEOUT)) as Arc<dyn Peer>)
        }))
    }

    /// Over the bus `connect` gives.
    pub fn over(connect: Connect) -> AtspiTabs {
        AtspiTabs {
            link: Link::new(connect),
            places: true,
            pages: false,
            title_format: None,
            found: Mutex::new(HashMap::new()),
        }
    }

    /// The same, telling frames of one app apart by place only when `places`.
    pub fn places(self, places: bool) -> AtspiTabs {
        AtspiTabs { places, ..self }
    }

    /// The same, naming tabs without a name from their page, and the shown one from the
    /// window title when Tilix's settings put the session name there (Tilix).
    pub fn titles_from_pages(self) -> AtspiTabs {
        self.title_format(Box::new(tilix_title_format))
    }

    /// As [`AtspiTabs::titles_from_pages`], with the title format from `format`.
    pub fn title_format(self, format: TitleFormat) -> AtspiTabs {
        AtspiTabs {
            pages: true,
            title_format: Some((format, Mutex::new(None))),
            ..self
        }
    }

    /// Tilix's window title format, read again after [`TITLE_FORMAT_KEPT`].
    fn current_title_format(&self) -> Option<String> {
        let (read, kept) = self.title_format.as_ref()?;
        let mut kept = lock(kept);
        match &*kept {
            Some((at, format)) if at.elapsed() < TITLE_FORMAT_KEPT => format.clone(),
            _ => {
                let format = read();
                *kept = Some((Instant::now(), format.clone()));
                format
            }
        }
    }

    /// Names the tabs that have no name from their pages, when asked to, and the shown one
    /// from `window_title` when it carries the session name.
    fn name_from_pages(&self, bus: &dyn Peer, tabs: &mut [TabAt], window_title: &str) {
        if !self.pages {
            return;
        }
        let deadline = Instant::now() + LOOK_BUDGET;
        for at in tabs.iter_mut().filter(|at| at.tab.title.trim().is_empty()) {
            if let Some(title) = page_title(bus, &at.node, deadline) {
                at.tab.title = title;
            }
        }
        let count = tabs.len();
        let Some((number, shown)) = tabs.iter_mut().enumerate().find(|(_, at)| at.tab.selected)
        else {
            return;
        };
        let named = self
            .current_title_format()
            .and_then(|format| session_name_in_title(&format, window_title, number + 1, count));
        if let Some(name) = named {
            shown.tab.title = name;
        }
    }

    /// The tab list of `window`, looked for again after a backoff.
    fn locate(&self, bus: &dyn Peer, window: &WindowInfo) -> Option<Node> {
        match lock(&self.found).get(&window.id) {
            Some(Ok(found)) if found.pid == window.pid => return Some(found.list.clone()),
            Some(Err(when)) if when.elapsed() < ATSPI_BACKOFF => return None,
            _ => {}
        }
        let deadline = Instant::now() + LOOK_BUDGET;
        let list = app_of(bus, window.pid)
            .and_then(|app| frame_of(bus, &app, window, self.places))
            .and_then(|frame| tab_list_in(bus, &frame, deadline));
        let entry = match &list {
            Some(list) => Ok(Found {
                pid: window.pid,
                list: list.clone(),
            }),
            None => Err(Instant::now()),
        };
        lock(&self.found).insert(window.id, entry);
        list
    }

    /// The window's tabs with their objects; a stale list is looked for once more.
    fn read(&self, window: &WindowInfo) -> Option<Read> {
        let bus = self.link.get()?;
        let cached = matches!(lock(&self.found).get(&window.id), Some(Ok(_)));
        let list = self.locate(bus.as_ref(), window)?;
        if let Some(mut tabs) = read_tab_list(bus.as_ref(), &list) {
            self.name_from_pages(bus.as_ref(), &mut tabs, &window.title);
            return Some((bus, list, tabs));
        }
        lock(&self.found).remove(&window.id);
        if !cached {
            return None;
        }
        let list = self.locate(bus.as_ref(), window)?;
        let mut tabs = read_tab_list(bus.as_ref(), &list)?;
        self.name_from_pages(bus.as_ref(), &mut tabs, &window.title);
        Some((bus, list, tabs))
    }
}

/// A window's tabs as read, with the bus and the list they came from.
type Read = (Arc<dyn Peer>, Node, Vec<TabAt>);

/// A connection that failed.
struct Dead;

impl Peer for Dead {
    fn calls(&self, calls: Vec<Call>) -> Vec<Option<Vec<Value>>> {
        vec![None; calls.len()]
    }

    fn alive(&self) -> bool {
        false
    }
}

impl TabSource for AtspiTabs {
    fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
        let (_, _, tabs) = self.read(window)?;
        Some(TabList {
            tabs: tabs.into_iter().map(|at| at.tab).collect(),
        })
    }

    fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
        let Some((bus, list, tabs)) = self.read(window) else {
            return false;
        };
        let shown = TabList {
            tabs: tabs.iter().map(|at| at.tab.clone()).collect(),
        };
        let Some(at) = pick(&shown, tab) else {
            return false;
        };
        select_tab(bus.as_ref(), &list, &tabs[at].node, tabs[at].child)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A bus answering recorded replies, keeping the calls made.
    #[derive(Default)]
    pub struct FakeBus {
        replies: Mutex<HashMap<String, Vec<Value>>>,
        pub made: Mutex<Vec<Call>>,
    }

    fn key(dest: &str, path: &str, member: &str, body: &[Value]) -> String {
        format!("{dest} {path} {member} {body:?}")
    }

    impl FakeBus {
        /// `member` on `path` of `dest` with `body` answers `reply`.
        pub fn on(
            &self,
            dest: &str,
            path: &str,
            member: &str,
            body: Vec<Value>,
            reply: Vec<Value>,
        ) {
            lock(&self.replies).insert(key(dest, path, member, &body), reply);
        }

        /// The members called on `path`.
        pub fn called(&self, path: &str) -> Vec<String> {
            lock(&self.made)
                .iter()
                .filter(|c| c.path == path)
                .map(|c| c.member.clone())
                .collect()
        }
    }

    impl Peer for FakeBus {
        fn calls(&self, calls: Vec<Call>) -> Vec<Option<Vec<Value>>> {
            let replies = lock(&self.replies);
            let out = calls
                .iter()
                .map(|c| {
                    replies
                        .get(&key(&c.dest, &c.path, &c.member, &c.body))
                        .cloned()
                })
                .collect();
            lock(&self.made).extend(calls);
            out
        }
    }

    fn nodes(bus: &str, paths: &[&str]) -> Vec<Value> {
        let items = paths
            .iter()
            .map(|p| Value::Struct(vec![Value::str(bus), Value::path(p)]))
            .collect();
        vec![Value::Array("(so)".into(), items)]
    }

    /// An object of app `bus` at `path`: role, name, state word and children.
    fn object(
        fake: &FakeBus,
        bus: &str,
        path: &str,
        role: u32,
        name: &str,
        state: u32,
        kids: &[&str],
    ) {
        fake.on(bus, path, "GetRole", vec![], vec![Value::U32(role)]);
        let name_of = vec![Value::str(ACCESSIBLE), Value::str("Name")];
        fake.on(
            bus,
            path,
            "Get",
            name_of,
            vec![Value::variant(Value::str(name))],
        );
        let words = Value::Array("u".into(), vec![Value::U32(state), Value::U32(0)]);
        fake.on(bus, path, "GetState", vec![], vec![words]);
        fake.on(bus, path, "GetChildren", vec![], nodes(bus, kids));
    }

    fn pid_of(fake: &FakeBus, bus: &str, pid: u32) {
        fake.on(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "GetConnectionUnixProcessID",
            vec![Value::str(bus)],
            vec![Value::U32(pid)],
        );
    }

    const SELECTED: u32 = 1 << STATE_SELECTED;
    const FOCUSED: u32 = 1 << STATE_FOCUSED;
    const P: &str = "/org/a11y/atspi/accessible/";

    /// GNOME Terminal (pid 44, two windows: "build" with three tabs, the second shown, and
    /// "notes") and Konsole with accessibility on (pid 149: the third tab focused, scroll
    /// buttons after the tabs), as gnome-terminal-server 3.44 and Konsole 21.12 answer.
    pub fn desktop() -> FakeBus {
        let fake = FakeBus::default();
        fake.on(REGISTRY, ROOT, "GetChildren", vec![], {
            let mut apps = nodes(":1.5", &[ROOT]);
            if let Value::Array(_, items) = &mut apps[0] {
                items.push(Value::Struct(vec![Value::str(":1.9"), Value::path(ROOT)]));
                items.push(Value::Struct(vec![Value::str(":1.12"), Value::path(ROOT)]));
            }
            apps
        });
        pid_of(&fake, ":1.5", 44);
        pid_of(&fake, ":1.9", 149);
        pid_of(&fake, ":1.12", 300);
        // GNOME Terminal.
        let gt = ":1.5";
        object(
            &fake,
            gt,
            ROOT,
            75,
            "gnome-terminal-server",
            0,
            &[&format!("{P}69"), &format!("{P}90")],
        );
        object(
            &fake,
            gt,
            &format!("{P}69"),
            ROLE_FRAME,
            "build",
            0,
            &[&format!("{P}70")],
        );
        object(
            &fake,
            gt,
            &format!("{P}70"),
            20,
            "",
            0,
            &[&format!("{P}71"), &format!("{P}72")],
        );
        object(
            &fake,
            gt,
            &format!("{P}71"),
            ROLE_MENU_BAR,
            "",
            0,
            &[&format!("{P}81")],
        );
        object(&fake, gt, &format!("{P}81"), ROLE_MENU, "File", 0, &[]);
        object(
            &fake,
            gt,
            &format!("{P}72"),
            ROLE_PAGE_TAB_LIST,
            "",
            0,
            &[&format!("{P}73"), &format!("{P}74"), &format!("{P}75")],
        );
        object(&fake, gt, &format!("{P}73"), ROLE_PAGE_TAB, "make", 0, &[]);
        object(
            &fake,
            gt,
            &format!("{P}74"),
            ROLE_PAGE_TAB,
            "vim",
            SELECTED,
            &[],
        );
        object(&fake, gt, &format!("{P}75"), ROLE_PAGE_TAB, "htop", 0, &[]);
        object(&fake, gt, &format!("{P}90"), ROLE_FRAME, "notes", 0, &[]);
        // Konsole.
        let k = ":1.9";
        let f = format!("{P}2147483692");
        object(&fake, k, ROOT, 75, "konsole", 0, &[&f]);
        object(
            &fake,
            k,
            &f,
            ROLE_FRAME,
            "src : bash",
            0,
            &[&format!("{P}1")],
        );
        let tabs: Vec<String> = (2..7).map(|n| format!("{P}{n}")).collect();
        let refs: Vec<&str> = tabs.iter().map(String::as_str).collect();
        object(&fake, k, &format!("{P}1"), ROLE_PAGE_TAB_LIST, "", 0, &refs);
        object(&fake, k, &tabs[0], ROLE_PAGE_TAB, "one", 0, &[]);
        object(&fake, k, &tabs[1], ROLE_PAGE_TAB, "two", 0, &[]);
        object(&fake, k, &tabs[2], ROLE_PAGE_TAB, "three", FOCUSED, &[]);
        object(&fake, k, &tabs[3], 43, "Scroll Left", 0, &[]);
        object(&fake, k, &tabs[4], 43, "Scroll Right", 0, &[]);
        fake
    }

    fn window(id: u32, pid: i32, title: &str) -> WindowInfo {
        WindowInfo {
            id,
            pid,
            app: "terminal".into(),
            title: title.into(),
            frame: Rect {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            display: 1,
            on_screen: true,
        }
    }

    fn titles(list: &TabList) -> Vec<(&str, &str, bool)> {
        list.tabs
            .iter()
            .map(|t| (t.id.as_str(), t.title.as_str(), t.selected))
            .collect()
    }

    fn source(fake: Arc<FakeBus>) -> AtspiTabs {
        AtspiTabs::over(Box::new(move || Some(fake.clone() as Arc<dyn Peer>)))
    }

    #[test]
    fn the_tabs_of_a_gtk_window_are_read_with_the_selected_one() {
        let fake = Arc::new(desktop());
        let tabs = source(fake.clone());
        let list = tabs.tabs(&window(7, 44, "build")).unwrap();
        assert_eq!(
            titles(&list),
            vec![
                ("0", "make", false),
                ("1", "vim", true),
                ("2", "htop", false)
            ]
        );
        // Menus are not looked into.
        assert!(fake
            .called(&format!("{P}71"))
            .iter()
            .all(|m| m != "GetChildren"));
        // The other window of the same app has no tab list.
        assert!(tabs.tabs(&window(8, 44, "notes")).is_none());
    }

    #[test]
    fn a_qt_tab_bar_marks_the_focused_tab_and_skips_its_buttons() {
        let tabs = source(Arc::new(desktop()));
        let list = tabs.tabs(&window(9, 149, "src : bash — Konsole")).unwrap();
        assert_eq!(
            titles(&list),
            vec![
                ("0", "one", false),
                ("1", "two", false),
                ("2", "three", true)
            ]
        );
    }

    #[test]
    fn an_app_not_on_the_bus_has_no_tabs_and_is_not_asked_again_at_once() {
        let fake = Arc::new(desktop());
        let tabs = source(fake.clone());
        assert!(tabs.tabs(&window(5, 999, "x")).is_none());
        let asked = fake.called(ROOT).len();
        assert!(tabs.tabs(&window(5, 999, "x")).is_none());
        assert_eq!(fake.called(ROOT).len(), asked);
    }

    #[test]
    fn the_tab_list_found_is_kept_for_the_window() {
        let fake = Arc::new(desktop());
        let tabs = source(fake.clone());
        let win = window(7, 44, "build");
        tabs.tabs(&win).unwrap();
        let frame = fake.called(&format!("{P}69")).len();
        tabs.tabs(&win).unwrap();
        assert_eq!(fake.called(&format!("{P}69")).len(), frame);
    }

    #[test]
    fn a_switch_selects_the_child_or_else_presses_the_tab() {
        let fake = Arc::new(desktop());
        let list = format!("{P}72");
        fake.on(
            ":1.5",
            &list,
            "SelectChild",
            vec![Value::I32(2)],
            vec![Value::Bool(true)],
        );
        let tabs = source(fake.clone());
        let win = window(7, 44, "build");
        let htop = TabRef {
            id: "2".into(),
            title: Some("htop".into()),
        };
        assert!(tabs.select(&win, &htop));
        assert!(fake.called(&list).contains(&"SelectChild".to_string()));
        // Konsole has no Selection: its tab is pressed.
        let second = format!("{P}3");
        fake.on(
            ":1.9",
            &second,
            "DoAction",
            vec![Value::I32(0)],
            vec![Value::Bool(true)],
        );
        let win = window(9, 149, "src : bash — Konsole");
        let two = TabRef {
            id: "1".into(),
            title: None,
        };
        assert!(tabs.select(&win, &two));
        let pressed = fake.called(&second);
        assert_eq!(pressed.iter().filter(|m| *m == "DoAction").count(), 1);
        // Neither works: refused.
        let one = TabRef {
            id: "0".into(),
            title: None,
        };
        assert!(!tabs.select(&win, &one));
    }

    #[test]
    fn frames_of_one_app_are_told_apart_by_title_then_by_place() {
        let fake = desktop();
        let app = Node::new(":1.5", ROOT);
        let frame = frame_of(&fake, &app, &window(1, 44, "notes"), true).unwrap();
        assert_eq!(frame.path, format!("{P}90"));
        assert!(frame_of(&fake, &app, &window(1, 44, "other"), true).is_none());
        // Two frames called alike: the one at the window's place.
        object(
            &fake,
            ":1.5",
            &format!("{P}90"),
            ROLE_FRAME,
            "build",
            0,
            &[],
        );
        let at = |x: i32| {
            vec![Value::Struct(vec![
                Value::I32(x),
                Value::I32(0),
                Value::I32(800),
                Value::I32(600),
            ])]
        };
        fake.on(
            ":1.5",
            &format!("{P}69"),
            "GetExtents",
            vec![Value::U32(0)],
            at(900),
        );
        fake.on(
            ":1.5",
            &format!("{P}90"),
            "GetExtents",
            vec![Value::U32(0)],
            at(0),
        );
        let frame = frame_of(&fake, &app, &window(1, 44, "build"), true).unwrap();
        assert_eq!(frame.path, format!("{P}90"));
        // On Wayland places say nothing: two frames called alike are no answer, a title that
        // fits one still is.
        assert!(frame_of(&fake, &app, &window(1, 44, "build"), false).is_none());
        object(
            &fake,
            ":1.5",
            &format!("{P}90"),
            ROLE_FRAME,
            "notes",
            0,
            &[],
        );
        let frame = frame_of(&fake, &app, &window(1, 44, "notes"), false).unwrap();
        assert_eq!(frame.path, format!("{P}90"));
    }

    #[test]
    fn the_walk_stops_at_its_limits() {
        let fake = FakeBus::default();
        // A chain deeper than the walk goes.
        for n in 0..40 {
            let kid = format!("/n{}", n + 1);
            object(&fake, ":1.1", &format!("/n{n}"), 20, "", 0, &[&kid]);
        }
        object(&fake, ":1.1", "/n40", ROLE_PAGE_TAB_LIST, "", 0, &[]);
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(tab_list_in(&fake, &Node::new(":1.1", "/n0"), deadline).is_none());
        assert!(fake.called("/n20").is_empty());
        // A wide level: no more objects than the limit are looked at.
        let wide: Vec<String> = (0..2000).map(|n| format!("/w{n}")).collect();
        let refs: Vec<&str> = wide.iter().map(String::as_str).collect();
        object(&fake, ":1.1", "/wide", 20, "", 0, &refs);
        assert!(tab_list_in(&fake, &Node::new(":1.1", "/wide"), deadline).is_none());
        let roles = lock(&fake.made)
            .iter()
            .filter(|c| c.path.starts_with("/w") && c.member == "GetRole")
            .count();
        assert!(roles <= MOST_NODES + 1, "{roles}");
        // Past the deadline nothing is looked at.
        assert!(tab_list_in(&fake, &Node::new(":1.1", "/n0"), Instant::now()).is_none());
    }

    #[test]
    fn object_lists_and_the_session_switch_are_read() {
        let list = nodes(":1.5", &["/a", "/b"]);
        assert_eq!(
            read_nodes(&list[0]),
            vec![Node::new(":1.5", "/a"), Node::new(":1.5", "/b")]
        );
        assert!(read_nodes(&Value::U32(1)).is_empty());
        let fake = FakeBus::default();
        assert_eq!(a11y_enabled(&fake), None);
        let get = |name: &str| vec![Value::str("org.a11y.Status"), Value::str(name)];
        fake.on(
            "org.a11y.Bus",
            "/org/a11y/bus",
            "Get",
            get("IsEnabled"),
            vec![Value::variant(Value::Bool(false))],
        );
        assert_eq!(a11y_enabled(&fake), Some(false));
        fake.on(
            "org.a11y.Bus",
            "/org/a11y/bus",
            "Get",
            get("ScreenReaderEnabled"),
            vec![Value::variant(Value::Bool(true))],
        );
        assert_eq!(a11y_enabled(&fake), Some(true));
    }

    /// Tilix 1.9 (pid 46) with its tabs hidden: two sessions, the second shown and split in
    /// two terminals, the second focused; each page holds its terminals' title bars.
    fn tilix() -> FakeBus {
        let fake = FakeBus::default();
        let t = ":1.11";
        fake.on(REGISTRY, ROOT, "GetChildren", vec![], nodes(t, &[ROOT]));
        pid_of(&fake, t, 46);
        object(&fake, t, ROOT, 75, "tilix", 0, &["/f"]);
        object(&fake, t, "/f", ROLE_FRAME, "Tilix: logs", 0, &["/l"]);
        object(&fake, t, "/l", ROLE_PAGE_TAB_LIST, "", 0, &["/s1", "/s2"]);
        object(&fake, t, "/s1", ROLE_PAGE_TAB, "", 0, &["/s1/p"]);
        object(&fake, t, "/s1/p", 39, "", 0, &["/s1/bar", "/s1/term"]);
        object(&fake, t, "/s1/bar", ROLE_TOGGLE_BUTTON, "1: ~/src", 0, &[]);
        object(&fake, t, "/s1/term", ROLE_TERMINAL, "Terminal", 0, &[]);
        object(&fake, t, "/s2", ROLE_PAGE_TAB, "", SELECTED, &["/s2/p"]);
        let kids = ["/s2/bar1", "/s2/x", "/s2/bar2", "/s2/term1", "/s2/term2"];
        object(&fake, t, "/s2/p", 39, "", 0, &kids);
        object(&fake, t, "/s2/bar1", ROLE_TOGGLE_BUTTON, "1: make", 0, &[]);
        object(&fake, t, "/s2/x", ROLE_TOGGLE_BUTTON, "", 0, &[]);
        object(&fake, t, "/s2/bar2", ROLE_TOGGLE_BUTTON, "2: logs", 0, &[]);
        object(&fake, t, "/s2/term1", ROLE_TERMINAL, "Terminal", 0, &[]);
        object(
            &fake,
            t,
            "/s2/term2",
            ROLE_TERMINAL,
            "Terminal",
            FOCUSED,
            &[],
        );
        fake
    }

    #[test]
    fn tilix_sessions_are_named_after_their_active_terminal() {
        let fake = Arc::new(tilix());
        let win = window(3, 46, "Tilix: logs");
        // Read as any app, the hidden tabs have no names.
        let plain = source(fake.clone()).tabs(&win).unwrap();
        assert!(plain.tabs.iter().all(|t| t.title.is_empty()));
        let tabs = source(fake.clone()).title_format(Box::new(|| None));
        let list = tabs.tabs(&win).unwrap();
        assert_eq!(
            titles(&list),
            vec![("0", "~/src", false), ("1", "logs", true)]
        );
        // The terminal and its contents are not looked into.
        assert!(fake.called("/s2/term2").iter().all(|m| m != "GetChildren"));
        assert_eq!(without_number("12: a: b"), "a: b");
        assert_eq!(without_number("x: a"), "x: a");
        assert_eq!(without_number(": a"), ": a");
    }

    #[test]
    fn a_named_tilix_session_is_read_from_the_window_title() {
        let fake = Arc::new(tilix());
        let format = |f: &'static str| -> TitleFormat { Box::new(move || Some(f.to_string())) };
        // Tilix 1.9 with its default title format: the shown session, named "Work", titles
        // the window "Tilix: Work"; the other one keeps its terminal's title.
        let tabs = source(fake.clone()).title_format(format("${appName}: ${sessionName}"));
        let list = tabs.tabs(&window(3, 46, "Tilix: Work")).unwrap();
        assert_eq!(
            titles(&list),
            vec![("0", "~/src", false), ("1", "Work", true)]
        );
        // A format without the session name, or a title that does not fit it: the page's.
        let tabs = source(fake.clone()).title_format(format("${appName}"));
        let list = tabs.tabs(&window(3, 46, "Tilix")).unwrap();
        assert_eq!(list.tabs[1].title, "logs");
        let tabs = source(fake.clone()).title_format(format("${appName}: ${sessionName}"));
        let list = tabs.tabs(&window(3, 46, "something else")).unwrap();
        assert_eq!(list.tabs[1].title, "logs");

        let name = |format: &str, title: &str| session_name_in_title(format, title, 2, 3);
        assert_eq!(
            name("${appName}: ${sessionName}", "Tilix: a: b"),
            Some("a: b".into())
        );
        assert_eq!(
            name(
                "[${sessionNumber}/${sessionCount}] ${sessionName} - ${appName}",
                "[2/3] w - Tilix"
            ),
            Some("w".into())
        );
        assert_eq!(name("${sessionName}", "w"), Some("w".into()));
        // Next to a terminal's variable the name has no known end.
        assert_eq!(name("${sessionName} ${title}", "w x"), None);
        assert_eq!(name("${activeTerminalTitle}", "w"), None);
        assert_eq!(name("${appName}: ${sessionName}", "Tilix: "), None);
        assert_eq!(
            gvariant_string("'${appName}: ${sessionName}'"),
            Some("${appName}: ${sessionName}".into())
        );
        assert_eq!(gvariant_string(r"'it\'s \\'"), Some(r"it's \".into()));
        assert_eq!(gvariant_string("\"it's\""), Some("it's".into()));
        assert_eq!(gvariant_string("@as []"), None);
    }

    #[test]
    fn names_fit_titles() {
        assert_eq!(fit("build", "build"), 3);
        assert_eq!(fit("src : bash", "src : bash — Konsole"), 2);
        assert_eq!(fit("", "x"), 0);
        assert_eq!(fit("a", "b"), 0);
    }
}
