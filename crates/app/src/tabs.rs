//! The tabs of a shared terminal window: read them for the viewer's tab strip, keep the viewer
//! current while the window is shared, and switch the terminal to a tab the viewer taps.
//!
//! Tabs come from a [`TabSource`]. Which source serves a window is chosen by its app's bundle
//! identifier ([`Terminals`]): only apps in [`TERMINAL_APPS`] have tabs shown at all, an app
//! with a source of its own registered uses that one (Nyx, over its socket), and the others
//! use the Accessibility source (tab groups of native macOS window tabs, Terminal.app, iTerm2,
//! Ghostty). On Linux an app is known by the class part of its X11 `WM_CLASS`, or by its
//! Wayland app_id on Sway; the sources find the window by its pid and title, and by its X11 id
//! where there is one. kitty's tabs come over its remote control, Konsole's over its D-Bus
//! interface, WezTerm's over its command line, Nyx's over its socket, and the others' over
//! AT-SPI ([`atspi`]: GNOME Terminal, Xfce Terminal, Tilix, MATE Terminal, Konsole with
//! accessibility on). An app without a source that works shows no strip.
//!
//! [`TabWatch`] polls the tabs of each session's shared window off the main thread and tells
//! the viewer when the list, a title or the selection changed:
//! `{"type":"window","state":"tabs","window":"<id>","tabs":[{"id","title","selected"}]}`.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use polter_json::{Object, Value};

use crate::window::{WindowInfo, WindowSystem};

/// How often the shared window's tabs are read while a session shares a terminal window.
pub const TAB_POLL: Duration = Duration::from_millis(1500);
/// Most tabs reported for one window.
const MOST_TABS: usize = 64;
/// Longest title reported, in characters; the viewer shortens further.
const LONGEST_TITLE: usize = 160;
/// Checks, and the wait before each, for a selected tab to show after a switch.
const SWITCH_CHECKS: u32 = 8;
const SWITCH_CHECK_PAUSE: Duration = Duration::from_millis(50);

/// Apps whose windows get a tab strip: bundle identifier and name.
pub const TERMINAL_APPS: &[(&str, &str)] = &[
    ("com.apple.Terminal", "Terminal"),
    ("com.googlecode.iterm2", "iTerm2"),
    ("com.mitchellh.ghostty", "Ghostty"),
    ("dev.warp.Warp-Stable", "Warp"),
    ("net.kovidgoyal.kitty", "kitty"),
    ("com.github.wez.wezterm", "WezTerm"),
    ("org.alacritty", "Alacritty"),
    ("co.zeit.hyper", "Hyper"),
    ("org.tabby", "Tabby"),
    (NYX_APP, "Nyx"),
    // The class part of WM_CLASS of X11 terminals (Ghostty's is its bundle identifier).
    #[cfg(target_os = "linux")]
    (KITTY_APP, "kitty"),
    #[cfg(target_os = "linux")]
    (WEZTERM_APP, "WezTerm"),
    #[cfg(target_os = "linux")]
    ("Gnome-terminal", "GNOME Terminal"),
    #[cfg(target_os = "linux")]
    ("org.gnome.Console", "Console"),
    #[cfg(target_os = "linux")]
    (KONSOLE_APP, "Konsole"),
    #[cfg(target_os = "linux")]
    ("XTerm", "XTerm"),
    #[cfg(target_os = "linux")]
    ("URxvt", "urxvt"),
    #[cfg(target_os = "linux")]
    ("Alacritty", "Alacritty"),
    #[cfg(target_os = "linux")]
    ("foot", "foot"),
    #[cfg(target_os = "linux")]
    (TILIX_APPS[0], "Tilix"),
    #[cfg(target_os = "linux")]
    ("Xfce4-terminal", "Xfce Terminal"),
    #[cfg(target_os = "linux")]
    ("Terminator", "Terminator"),
    #[cfg(target_os = "linux")]
    ("Mate-terminal", "MATE Terminal"),
    #[cfg(target_os = "linux")]
    ("Lxterminal", "LXTerminal"),
    #[cfg(target_os = "linux")]
    ("Tabby", "Tabby"),
    // The app_id of Wayland terminals where it is not their X11 class (kitty, WezTerm, foot,
    // Alacritty, Ghostty and GNOME Console use the same name for both), as Sway 1.12 lists
    // them.
    #[cfg(target_os = "linux")]
    ("org.gnome.Terminal", "GNOME Terminal"),
    #[cfg(target_os = "linux")]
    ("org.gnome.Ptyxis", "Ptyxis"),
    #[cfg(target_os = "linux")]
    (KONSOLE_WAYLAND_APP, "Konsole"),
    #[cfg(target_os = "linux")]
    ("footclient", "foot"),
    #[cfg(target_os = "linux")]
    (TILIX_APPS[1], "Tilix"),
    #[cfg(target_os = "linux")]
    (TILIX_APPS[2], "Tilix"),
    #[cfg(target_os = "linux")]
    ("xfce4-terminal", "Xfce Terminal"),
    #[cfg(target_os = "linux")]
    ("terminator", "Terminator"),
    #[cfg(target_os = "linux")]
    ("mate-terminal", "MATE Terminal"),
    #[cfg(target_os = "linux")]
    ("lxterminal", "LXTerminal"),
];

/// Bundle identifier of Nyx, whose tabs come over its socket.
pub const NYX_APP: &str = "dev.nyx.terminal";

/// WM_CLASS class of kitty, whose tabs come over its remote control.
#[cfg(target_os = "linux")]
pub const KITTY_APP: &str = "kitty";

/// WM_CLASS class of Konsole, whose tabs come over its D-Bus interface first.
#[cfg(target_os = "linux")]
pub const KONSOLE_APP: &str = "konsole";

/// app_id of Konsole on Wayland.
#[cfg(target_os = "linux")]
pub const KONSOLE_WAYLAND_APP: &str = "org.kde.konsole";

/// Tilix, whose tabs are named from their pages: its WM_CLASS class, and its Wayland app_id
/// (its application id, or its program name when it registers none).
#[cfg(target_os = "linux")]
pub const TILIX_APPS: [&str; 3] = ["Tilix", "com.gexperts.Tilix", "tilix"];

/// WM_CLASS class of WezTerm, whose tabs come over its command line.
#[cfg(target_os = "linux")]
pub const WEZTERM_APP: &str = "org.wezfurlong.wezterm";

#[cfg(target_os = "linux")]
pub mod atspi;
#[cfg(target_os = "linux")]
pub mod konsole;
#[cfg(target_os = "linux")]
pub mod wezterm;

/// Whether the app with bundle identifier `app` is a terminal.
pub fn is_terminal(app: &str) -> bool {
    TERMINAL_APPS.iter().any(|(id, _)| *id == app)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One tab of a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    /// Names the tab in a switch request; its place in the tab bar for the sources here.
    pub id: String,
    /// Title; private, never logged.
    pub title: String,
    /// The tab shown.
    pub selected: bool,
}

/// The tabs of a window in tab bar order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TabList {
    /// The tabs.
    pub tabs: Vec<Tab>,
}

impl TabList {
    /// `[{"id","title","selected"}]`.
    pub fn to_json(&self) -> Value {
        Value::Array(
            self.tabs
                .iter()
                .map(|tab| {
                    Value::Object(polter_json::object! {
                        "id" => tab.id.as_str(),
                        "title" => tab.title.as_str(),
                        "selected" => tab.selected,
                    })
                })
                .collect(),
        )
    }
}

/// A tab a viewer asks for: its id, and the title the viewer showed for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabRef {
    /// [`Tab::id`].
    pub id: String,
    /// [`Tab::title`] as the viewer last saw it.
    pub title: Option<String>,
}

/// Reads and switches the tabs of a window. Calls may block for a short while (an app that
/// does not answer); they are never made on the main thread.
pub trait TabSource: Send + Sync {
    /// The window's tabs; `None` when it has none or they cannot be read.
    fn tabs(&self, window: &WindowInfo) -> Option<TabList>;
    /// Shows tab `tab` of the window (without bringing the window forward); false when it
    /// could not.
    fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool;
}

/// The place in `list` of the tab a viewer asked for: by id; when the tab at that place has
/// another title now and exactly one tab has the title asked for, that one (a tab was opened,
/// closed or moved meanwhile). Titles that change on their own (a spinner) keep the place.
pub fn pick(list: &TabList, tab: &TabRef) -> Option<usize> {
    let at = list.tabs.iter().position(|t| t.id == tab.id);
    let Some(title) = tab.title.as_deref() else {
        return at;
    };
    if at.is_some_and(|at| list.tabs[at].title == title) {
        return at;
    }
    let mut same = list
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| t.title == title);
    match (same.next(), same.next()) {
        (Some((only, _)), None) => Some(only),
        _ => at,
    }
}

/// A list as reported: titles trimmed, control characters made spaces, long titles cut, at
/// most [`MOST_TABS`] tabs and one selected; `None` when empty.
pub fn tidy(list: Option<TabList>) -> Option<TabList> {
    let mut list = list?;
    list.tabs.truncate(MOST_TABS);
    let mut selected = false;
    for tab in &mut list.tabs {
        let clean: String = tab
            .title
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        tab.title = clean.trim().chars().take(LONGEST_TITLE).collect();
        tab.selected = tab.selected && !selected;
        selected |= tab.selected;
    }
    (!list.tabs.is_empty()).then_some(list)
}

/// Several sources for one app, the most precise first: the first that reads a window's tabs
/// serves it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct FirstOf(pub Vec<Arc<dyn TabSource>>);

impl TabSource for FirstOf {
    fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
        self.0.iter().find_map(|source| source.tabs(window))
    }

    fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
        self.0
            .iter()
            .find(|source| source.tabs(window).is_some())
            .is_some_and(|source| source.select(window, tab))
    }
}

/// The tab sources by app.
pub struct Terminals {
    system: Arc<dyn WindowSystem>,
    /// For terminals without a source of their own.
    fallback: Option<Arc<dyn TabSource>>,
    /// Bundle identifier -> its own source.
    own: HashMap<String, Arc<dyn TabSource>>,
}

impl Terminals {
    /// No sources yet over `system`; `fallback` serves terminals without one of their own.
    pub fn new(system: Arc<dyn WindowSystem>, fallback: Option<Arc<dyn TabSource>>) -> Terminals {
        Terminals {
            system,
            fallback,
            own: HashMap::new(),
        }
    }

    /// The sources of this computer: on macOS the Accessibility source and Nyx over its
    /// socket; on Linux AT-SPI, kitty over its remote control, WezTerm over its command line,
    /// Tilix over AT-SPI with tabs named from their pages, and Konsole over D-Bus and Nyx over
    /// its socket before AT-SPI. Windows has none, so no window shows tabs there.
    pub fn live(system: Arc<dyn WindowSystem>) -> Terminals {
        #[cfg(target_os = "macos")]
        {
            let mut terminals = Terminals::new(system, Some(Arc::new(mac::AxTabs)));
            if let Some(nyx) = nyx::NyxTabs::live() {
                terminals.register(NYX_APP, Arc::new(nyx));
            }
            terminals
        }
        #[cfg(target_os = "linux")]
        {
            // Window frames are screen places AT-SPI extents can be held against on X11 only.
            let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
            let atspi: Arc<dyn TabSource> = Arc::new(atspi::AtspiTabs::new().places(!wayland));
            let mut terminals = Terminals::new(system, Some(atspi.clone()));
            terminals.register(KITTY_APP, Arc::new(kitty::KittyTabs::new()));
            let konsole: Arc<dyn TabSource> = Arc::new(konsole::KonsoleTabs::new());
            let konsole: Arc<dyn TabSource> = Arc::new(FirstOf(vec![konsole, atspi.clone()]));
            terminals.register(KONSOLE_APP, konsole.clone());
            terminals.register(KONSOLE_WAYLAND_APP, konsole);
            terminals.register(WEZTERM_APP, Arc::new(wezterm::WezTermTabs));
            let tilix = atspi::AtspiTabs::new().places(!wayland).titles_from_pages();
            let tilix: Arc<dyn TabSource> = Arc::new(tilix);
            for app in TILIX_APPS {
                terminals.register(app, tilix.clone());
            }
            // Silent until Nyx's socket exists.
            if let Some(nyx) = nyx::NyxTabs::live() {
                terminals.register(NYX_APP, Arc::new(FirstOf(vec![Arc::new(nyx), atspi])));
            }
            terminals
        }
        #[cfg(target_os = "windows")]
        Terminals::new(system, None)
    }

    /// Serves the terminal with bundle identifier `app` from `source` instead of the fallback.
    pub fn register(&mut self, app: &str, source: Arc<dyn TabSource>) {
        self.own.insert(app.to_string(), source);
    }

    /// The window system.
    pub fn system(&self) -> &Arc<dyn WindowSystem> {
        &self.system
    }

    /// The source of a window's tabs: none unless its app is a terminal.
    pub fn source(&self, window: &WindowInfo) -> Option<Arc<dyn TabSource>> {
        let app = self.system.app_id(window)?;
        if !is_terminal(&app) {
            return None;
        }
        self.own.get(&app).or(self.fallback.as_ref()).cloned()
    }

    /// The window's tabs, tidied; `None` when it has none to show.
    pub fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
        tidy(self.source(window)?.tabs(window))
    }
}

/// How a [`TabWatch`] finds the window a session shares (see [`TabHooks::shared`]).
pub type SharedWindow = Box<dyn Fn(&str, bool) -> Option<Option<WindowInfo>> + Send + Sync>;
/// How a [`TabWatch`] sends a session a message (see [`TabHooks::post`]).
pub type PostText = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// What a [`TabWatch`] needs from the host.
pub struct TabHooks {
    /// The window session `session` shares now: `None` when the session is gone, `Some(None)`
    /// when it shows a whole display. With `follow`, a tab switched to since is followed first
    /// and the viewer told (a native tab is a window of its own).
    pub shared: SharedWindow,
    /// Sends a text message to a session; false when it did not go.
    pub post: PostText,
}

/// Why a tab switch failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabError {
    /// The session ended.
    SessionGone,
    /// The session shares no window, or it closed.
    NoWindow,
    /// The window has no tabs that can be read.
    NoTabs,
    /// No such tab.
    NoSuchTab,
    /// The terminal did not switch.
    Refused,
}

#[derive(Default)]
struct WatchState {
    /// Session -> the window and list last sent to it (`None`: nothing sent yet).
    sessions: HashMap<String, Option<(u32, TabList)>>,
    running: bool,
    poke: bool,
}

/// Watches the tabs of the windows sessions share.
pub struct TabWatch {
    me: Weak<TabWatch>,
    terminals: Terminals,
    hooks: TabHooks,
    /// Time between reads; `None`: no thread, [`TabWatch::tick`] is called by hand (tests).
    period: Option<Duration>,
    state: Mutex<WatchState>,
    wake: Condvar,
}

/// The message telling a viewer the tabs of window `window`.
pub fn tabs_message(window: u32, list: &TabList) -> String {
    let message = polter_json::object! {
        "type" => "window",
        "state" => "tabs",
        "window" => window.to_string(),
        "tabs" => list.to_json(),
    };
    polter_json::to_string(&Value::Object(message)).unwrap_or_default()
}

impl TabWatch {
    /// A watch over `terminals`, reading every `period`.
    pub fn new(terminals: Terminals, hooks: TabHooks, period: Option<Duration>) -> Arc<TabWatch> {
        Arc::new_cyclic(|me| TabWatch {
            me: me.clone(),
            terminals,
            hooks,
            period,
            state: Mutex::new(WatchState::default()),
            wake: Condvar::new(),
        })
    }

    /// Session `session` shares a window now: its tabs are read at once and then watched
    /// until it ends or shows a whole display.
    pub fn watch(&self, session: &str) {
        let start = {
            let mut state = lock(&self.state);
            state.sessions.entry(session.to_string()).or_default();
            state.poke = true;
            let start = !state.running && self.period.is_some();
            state.running |= start;
            start
        };
        self.wake.notify_all();
        if !start {
            return;
        }
        let weak = self.me.clone();
        std::thread::spawn(move || run(weak));
    }

    /// The tabs to put in an answer about `window`, as JSON. The watch sends them once more
    /// on its first read: an answer may reach the viewer before its session does.
    pub fn answer(&self, window: &WindowInfo) -> Value {
        self.terminals.tabs(window).unwrap_or_default().to_json()
    }

    /// Reads the tabs of every watched session's window once and tells the viewers whose
    /// list changed. A session that ended is dropped, and so is one that shows a whole
    /// display (after its viewer is told the tabs are gone).
    pub fn tick(&self) {
        let sessions: Vec<String> = lock(&self.state).sessions.keys().cloned().collect();
        for session in sessions {
            let shared = (self.hooks.shared)(&session, false);
            let now = match &shared {
                Some(Some(window)) => {
                    Some((window.id, self.terminals.tabs(window).unwrap_or_default()))
                }
                _ => None,
            };
            let mut state = lock(&self.state);
            let Some(sent) = state.sessions.get(&session).cloned() else {
                continue;
            };
            match (shared, now) {
                (None, _) => {
                    state.sessions.remove(&session);
                }
                (Some(_), Some((window, list))) => {
                    let quiet = sent.is_none() && list.tabs.is_empty();
                    if quiet || sent.as_ref() == Some(&(window, list.clone())) {
                        continue;
                    }
                    drop(state);
                    if (self.hooks.post)(&session, &tabs_message(window, &list)) {
                        if let Some(sent) = lock(&self.state).sessions.get_mut(&session) {
                            *sent = Some((window, list));
                        }
                    }
                }
                (Some(_), None) => {
                    state.sessions.remove(&session);
                    drop(state);
                    if let Some((window, _)) = sent.filter(|(_, list)| !list.tabs.is_empty()) {
                        (self.hooks.post)(&session, &tabs_message(window, &TabList::default()));
                    }
                }
            }
        }
    }

    /// Switches the window session `session` shares to the tab `tab`, brings the window
    /// forward as a press does, and gives the window shown then (another one after a native
    /// tab switch, which the viewer is told about with `moved`) with its tabs.
    pub fn switch(&self, session: &str, tab: &TabRef) -> Result<(WindowInfo, TabList), TabError> {
        let window = (self.hooks.shared)(session, true)
            .ok_or(TabError::SessionGone)?
            .ok_or(TabError::NoWindow)?;
        let source = self.terminals.source(&window).ok_or(TabError::NoTabs)?;
        let list = tidy(source.tabs(&window)).ok_or(TabError::NoTabs)?;
        let at = pick(&list, tab).ok_or(TabError::NoSuchTab)?;
        let chosen = TabRef {
            id: list.tabs[at].id.clone(),
            title: None,
        };
        if !list.tabs[at].selected && !source.select(&window, &chosen) {
            return Err(TabError::Refused);
        }
        let mut now = window.clone();
        let mut fresh = None;
        if !list.tabs[at].selected {
            for _ in 0..SWITCH_CHECKS {
                std::thread::sleep(SWITCH_CHECK_PAUSE);
                if let Some(Some(next)) = (self.hooks.shared)(session, true) {
                    now = next;
                }
                if now.id != window.id {
                    break;
                }
                let read = self.terminals.tabs(&now);
                if read
                    .as_ref()
                    .is_some_and(|read| read.tabs.iter().any(|t| t.id == chosen.id && t.selected))
                {
                    fresh = read;
                    break;
                }
            }
            // A native tab may come on screen a moment after its button shows it selected.
            if let Some(Some(next)) = (self.hooks.shared)(session, true) {
                if next.id != now.id {
                    fresh = None;
                }
                now = next;
            }
        }
        self.terminals.system().raise(&now);
        let list = fresh
            .or_else(|| self.terminals.tabs(&now))
            .unwrap_or_default();
        if let Some(sent) = lock(&self.state).sessions.get_mut(session) {
            *sent = Some((now.id, list.clone()));
        }
        Ok((now, list))
    }

    /// Waits a period, or until a session is added; false once nothing is watched (the
    /// thread then ends, and the next [`TabWatch::watch`] starts another).
    fn wait(&self) -> bool {
        let period = self.period.unwrap_or(TAB_POLL);
        let mut state = lock(&self.state);
        if state.sessions.is_empty() {
            state.running = false;
            return false;
        }
        if !state.poke {
            state = self
                .wake
                .wait_timeout(state, period)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        state.poke = false;
        true
    }
}

fn run(weak: Weak<TabWatch>) {
    loop {
        let Some(watch) = weak.upgrade() else {
            return;
        };
        watch.tick();
        if !watch.wait() {
            return;
        }
    }
}

/// Reads a tab switch request: `{"tab": "<id>", "title": "<title seen>"}`.
pub fn read_tab_ref(body: &Object) -> Option<TabRef> {
    let id = body.str("tab")?.trim();
    (!id.is_empty() && id.len() <= 64).then(|| TabRef {
        id: id.to_string(),
        title: body.str("title").map(str::to_string),
    })
}

/// Tabs over the Accessibility tree: the window's tab group (native window tabs, Terminal.app,
/// iTerm2, Ghostty) and its radio buttons.
#[cfg(target_os = "macos")]
mod mac {
    use std::time::{Duration, Instant};

    use polter_transfer::ax::{self, AxElement};

    use super::{pick, Tab, TabList, TabRef, TabSource};
    use crate::window::WindowInfo;

    /// Seconds each Accessibility call may wait for the terminal.
    const AX_LIMIT_SECS: f32 = 0.3;
    /// How deep under the window a tab group is looked for.
    const SEARCH_DEPTH: usize = 3;
    /// Most elements looked at in that search.
    const SEARCH_BUDGET: usize = 80;
    /// Longest a whole read may take, however many calls it needs: a terminal that does not
    /// answer gives no tabs rather than holding up a request or the watch.
    const READ_LIMIT: Duration = Duration::from_secs(1);

    pub(super) struct AxTabs;

    /// The window's element: by window number, else by frame.
    fn window_element(window: &WindowInfo) -> Option<AxElement> {
        let app = AxElement::application(window.pid, AX_LIMIT_SECS)?;
        let mut by_frame = None;
        for candidate in app.elements_attribute(ax::K_AX_WINDOWS) {
            match candidate.window_number() {
                Some(number) if number == window.id => return Some(candidate),
                Some(_) => continue,
                None => {}
            }
            let same = candidate.frame().is_some_and(|(origin, size)| {
                (origin.x - window.frame.x).abs() < 1.0
                    && (origin.y - window.frame.y).abs() < 1.0
                    && (size.width - window.frame.width).abs() < 1.0
            });
            if same && by_frame.is_none() {
                by_frame = Some(candidate);
            }
        }
        by_frame
    }

    /// The first tab group under `window`, breadth first, within the depth and budget.
    fn tab_group(window: &AxElement, started: Instant) -> Option<AxElement> {
        let mut level = vec![window.retained()];
        let mut budget = SEARCH_BUDGET;
        for _ in 0..SEARCH_DEPTH {
            let mut next = Vec::new();
            for element in &level {
                for child in element.elements_attribute(ax::K_AX_CHILDREN) {
                    if budget == 0 || started.elapsed() > READ_LIMIT {
                        return None;
                    }
                    budget -= 1;
                    let role = child.string_attribute(ax::K_AX_ROLE);
                    if role.as_deref() == Some(ax::K_AX_TAB_GROUP_ROLE) {
                        return Some(child);
                    }
                    next.push(child);
                }
            }
            level = next;
        }
        None
    }

    /// The tab buttons of a tab group, in order.
    fn buttons(group: &AxElement) -> Vec<AxElement> {
        let tabs = group.elements_attribute(ax::K_AX_TABS);
        let all = match tabs.is_empty() {
            true => group.elements_attribute(ax::K_AX_CHILDREN),
            false => tabs,
        };
        all.into_iter()
            .filter(|b| {
                b.string_attribute(ax::K_AX_ROLE).as_deref() == Some(ax::K_AX_RADIO_BUTTON_ROLE)
            })
            .collect()
    }

    fn read(window: &WindowInfo) -> Option<(TabList, Vec<AxElement>)> {
        if !ax::is_process_trusted() {
            return None;
        }
        let started = Instant::now();
        let group = tab_group(&window_element(window)?, started)?;
        let buttons = buttons(&group);
        let mut tabs = Vec::with_capacity(buttons.len());
        for (at, button) in buttons.iter().enumerate() {
            if started.elapsed() > READ_LIMIT {
                return None;
            }
            tabs.push(Tab {
                id: at.to_string(),
                title: button
                    .string_attribute(ax::K_AX_TITLE)
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| button.string_attribute(ax::K_AX_DESCRIPTION))
                    .unwrap_or_default(),
                selected: button.number_attribute(ax::K_AX_VALUE) == Some(1),
            });
        }
        Some((TabList { tabs }, buttons))
    }

    impl TabSource for AxTabs {
        fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
            read(window).map(|(list, _)| list)
        }

        fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
            let Some((list, buttons)) = read(window) else {
                return false;
            };
            pick(&list, tab)
                .and_then(|at| buttons.get(at))
                .is_some_and(|button| button.perform(ax::K_AX_PRESS))
        }
    }
}

/// Tabs of Nyx, which draws its own tab bar, over its control socket: one request per
/// connection (the request line, the write side shut, the answer read to the end).
/// - `nyx 1 tabs` -> `ok`, then `<window number>\t<tab index>\t<selected 1|0>\t<title>` per tab
///   of every window;
/// - `nyx 1 tab <window number> <tab index>` -> `ok` (the window is not raised).
///
/// Anything else (`error ...`, a closed connection, no socket, a slow answer, a line that does
/// not read) is "no tabs". Nyx keeps a window's number across its tabs.
#[cfg(unix)]
pub mod nyx {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::{lock, pick, Tab, TabList, TabRef, TabSource};
    use crate::window::WindowInfo;

    /// How long one request may take.
    pub const NYX_TIMEOUT: Duration = Duration::from_secs(1);
    /// How long a missing socket is not asked again.
    pub const NYX_BACKOFF: Duration = Duration::from_secs(15);
    /// Largest answer read.
    const LARGEST_ANSWER: usize = 256 * 1024;

    /// The tabs of window `window` in an answer to `nyx 1 tabs`, in tab order; `None` for an
    /// answer that is not `ok`, has a line that does not read, or lists no tab of the window.
    pub fn parse_tabs(answer: &str, window: u32) -> Option<TabList> {
        let mut lines = answer.split('\n');
        if lines.next()?.trim_end_matches('\r') != "ok" {
            return None;
        }
        let mut found: Vec<(usize, Tab)> = Vec::new();
        for line in lines {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            let mut fields = line.splitn(4, '\t');
            let number: u32 = fields.next()?.parse().ok()?;
            let index: usize = fields.next()?.parse().ok()?;
            let selected = match fields.next()? {
                "1" => true,
                "0" => false,
                _ => return None,
            };
            let title = fields.next()?;
            if number != window || found.iter().any(|(at, _)| *at == index) {
                continue;
            }
            found.push((
                index,
                Tab {
                    id: index.to_string(),
                    title: title.to_string(),
                    selected,
                },
            ));
        }
        found.sort_by_key(|(at, _)| *at);
        let tabs: Vec<Tab> = found.into_iter().map(|(_, tab)| tab).collect();
        (!tabs.is_empty()).then_some(TabList { tabs })
    }

    /// Where Nyx listens, from the environment `var` reads: on macOS
    /// `~/Library/Application Support/Nyx/nyx.sock`. Elsewhere a socket belongs in the
    /// per-user runtime folder (XDG Base Directory: private to the user, cleared at logout),
    /// so `$XDG_RUNTIME_DIR/nyx/nyx.sock`, the folder lowercase as runtime folders are; without
    /// one, the app's data folder `$XDG_DATA_HOME/Nyx/nyx.sock`, by default
    /// `~/.local/share/Nyx/nyx.sock`. Relative folders are ignored, as the specification says.
    pub fn socket_path(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
        let folder = |name: &str| {
            var(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        if cfg!(target_os = "macos") {
            return Some(folder("HOME")?.join("Library/Application Support/Nyx/nyx.sock"));
        }
        if let Some(runtime) = folder("XDG_RUNTIME_DIR") {
            return Some(runtime.join("nyx/nyx.sock"));
        }
        let data = folder("XDG_DATA_HOME").or_else(|| Some(folder("HOME")?.join(".local/share")));
        Some(data?.join("Nyx/nyx.sock"))
    }

    /// Whether an answer is `ok`.
    pub fn is_ok(answer: &str) -> bool {
        answer.split('\n').next().map(|l| l.trim_end_matches('\r')) == Some("ok")
    }

    /// The window numbers in an answer to `nyx 1 tabs`, each once.
    pub fn window_numbers(answer: &str) -> Vec<u32> {
        let mut numbers: Vec<u32> = answer
            .split('\n')
            .skip(1)
            .filter_map(|line| line.split('\t').next()?.parse().ok())
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        numbers
    }

    /// Nyx's tabs over the socket at `socket`.
    pub struct NyxTabs {
        socket: PathBuf,
        timeout: Duration,
        backoff: Duration,
        /// Until when a missing socket is not asked again.
        missing_until: Mutex<Option<Instant>>,
        /// A window whose number Nyx does not list is its only window, if it has one: on
        /// Wayland the number a window is shared by (a hash of its toplevel identifier) is one
        /// Nyx cannot know.
        lone: bool,
    }

    impl NyxTabs {
        /// Over the socket at `socket`.
        pub fn new(socket: PathBuf, timeout: Duration, backoff: Duration) -> NyxTabs {
            NyxTabs {
                socket,
                timeout,
                backoff,
                missing_until: Mutex::new(None),
                lone: false,
            }
        }

        /// The same, taking a window Nyx does not number as its only window.
        pub fn lone_window(self) -> NyxTabs {
            NyxTabs { lone: true, ..self }
        }

        /// Over the socket of this platform ([`socket_path`]).
        pub fn live() -> Option<NyxTabs> {
            let socket = socket_path(|name| std::env::var_os(name))?;
            let nyx = NyxTabs::new(socket, NYX_TIMEOUT, NYX_BACKOFF);
            Some(match cfg!(target_os = "linux") {
                true => nyx.lone_window(),
                false => nyx,
            })
        }

        /// Sends one request; the answer, or `None` when there is none in time.
        pub fn ask(&self, request: &str) -> Option<String> {
            if lock(&self.missing_until).is_some_and(|until| Instant::now() < until) {
                return None;
            }
            let mut stream = match UnixStream::connect(&self.socket) {
                Ok(stream) => stream,
                Err(e) => {
                    if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) {
                        *lock(&self.missing_until) = Some(Instant::now() + self.backoff);
                    }
                    return None;
                }
            };
            *lock(&self.missing_until) = None;
            let started = Instant::now();
            // Both set before anything is sent: macOS refuses a timeout on a socket whose
            // other end has closed already. A slow trickle is cut once past the deadline.
            stream.set_write_timeout(Some(self.timeout)).ok()?;
            stream.set_read_timeout(Some(self.timeout)).ok()?;
            stream.write_all(request.as_bytes()).ok()?;
            stream.shutdown(std::net::Shutdown::Write).ok()?;
            let mut answer = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                if started.elapsed() > self.timeout {
                    return None;
                }
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => answer.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                }
                if answer.len() > LARGEST_ANSWER {
                    return None;
                }
            }
            String::from_utf8(answer).ok()
        }
    }

    impl NyxTabs {
        /// The number Nyx gives `window`, and its tabs.
        fn read(&self, window: &WindowInfo) -> Option<(u32, TabList)> {
            let answer = self.ask("nyx 1 tabs\n")?;
            if let Some(list) = parse_tabs(&answer, window.id) {
                return Some((window.id, list));
            }
            let numbers = window_numbers(&answer);
            let [only] = numbers[..] else {
                return None;
            };
            self.lone
                .then(|| parse_tabs(&answer, only))
                .flatten()
                .map(|list| (only, list))
        }
    }

    impl TabSource for NyxTabs {
        fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
            self.read(window).map(|(_, list)| list)
        }

        fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
            let Some((number, list)) = self.read(window) else {
                return false;
            };
            let Some(at) = pick(&list, tab) else {
                return false;
            };
            let request = format!("nyx 1 tab {number} {}\n", list.tabs[at].id);
            self.ask(&request).is_some_and(|answer| is_ok(&answer))
        }
    }
}

/// kitty's tabs over its remote control (`kitty @ ls`, `kitty @ focus-tab`). It answers when
/// the user allowed remote control and kitty listens on a socket (`allow_remote_control` and
/// `listen_on` in kitty.conf); the address is read from `KITTY_LISTEN_ON` in the environment of
/// a process kitty started.
#[cfg(target_os = "linux")]
pub mod kitty {
    use std::collections::HashMap;
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use polter_json::{Object, Value};

    use super::atspi::fit;
    use super::{lock, pick, Tab, TabList, TabRef, TabSource};
    use crate::window::WindowInfo;

    /// How long one `kitty @` call may take.
    pub const KITTY_TIMEOUT: Duration = Duration::from_secs(2);
    /// How long a kitty without a remote control address is not looked at again.
    pub const KITTY_BACKOFF: Duration = Duration::from_secs(15);
    /// Largest answer read.
    const LARGEST_ANSWER: u64 = 4 * 1024 * 1024;

    /// The tabs of the kitty window `window` in a `kitty @ ls` answer, in tab bar order; ids
    /// are kitty's tab ids. `None` when the answer does not read or has no such window. The
    /// selected tab is the active one (`is_active`, or `is_focused` before kitty 0.25).
    ///
    /// The OS window is the one whose `platform_window_id` is the window's X11 id. On Wayland
    /// kitty knows no such id (`null`): the window is then the only OS window of the process,
    /// or the one whose active tab fits the window's title best, by the title of its active
    /// window (which kitty gives the OS window) or its own; a tie is no answer.
    pub fn parse_ls(answer: &[u8], window: &WindowInfo) -> Option<TabList> {
        let Ok(Value::Array(os_windows)) = polter_json::parse(answer) else {
            return None;
        };
        let os_windows: Vec<&Object> = os_windows.iter().filter_map(Value::as_object).collect();
        let by_id = os_windows
            .iter()
            .find(|w| w.int("platform_window_id") == Some(i64::from(window.id)));
        let os_window = match by_id {
            Some(found) => *found,
            None => by_title(&os_windows, &window.title)?,
        };
        let tabs: Vec<Tab> = os_window
            .object_array("tabs")?
            .into_iter()
            .filter_map(|tab| {
                Some(Tab {
                    id: tab.int("id")?.to_string(),
                    title: tab.str("title").unwrap_or_default().to_string(),
                    selected: active(tab),
                })
            })
            .collect();
        (!tabs.is_empty()).then_some(TabList { tabs })
    }

    fn active(tab: &Object) -> bool {
        tab.bool("is_active")
            .or_else(|| tab.bool("is_focused"))
            .unwrap_or(false)
    }

    /// Among the OS windows without a platform id, the only one or the one whose active tab's
    /// title fits `title` best.
    fn by_title<'a>(os_windows: &[&'a Object], title: &str) -> Option<&'a Object> {
        let unnamed: Vec<&Object> = os_windows
            .iter()
            .copied()
            .filter(|w| w.int("platform_window_id").is_none())
            .collect();
        if let [only] = unnamed[..] {
            return Some(only);
        }
        let score = |w: &Object| {
            let tabs = w.object_array("tabs").unwrap_or_default();
            let Some(tab) = tabs.into_iter().find(|tab| active(tab)) else {
                return 0;
            };
            let shown = tab
                .object_array("windows")
                .unwrap_or_default()
                .into_iter()
                .find(|pane| active(pane))
                .map_or(0, |pane| fit(pane.str("title").unwrap_or_default(), title));
            shown.max(fit(tab.str("title").unwrap_or_default(), title))
        };
        let best = unnamed.iter().map(|w| score(w)).max().filter(|b| *b > 0)?;
        let mut alike = unnamed.into_iter().filter(|w| score(w) == best);
        match (alike.next(), alike.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    }

    /// `KITTY_LISTEN_ON` in a process environment as `/proc/<pid>/environ` holds it.
    pub fn listen_on_in(environ: &[u8]) -> Option<String> {
        environ
            .split(|b| *b == 0)
            .find_map(|var| var.strip_prefix(b"KITTY_LISTEN_ON="))
            .and_then(|value| std::str::from_utf8(value).ok())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    /// The parent pid in a `/proc/<pid>/stat` line (the field after the command name).
    pub fn parent_in(stat: &str) -> Option<i32> {
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(1)?.parse().ok()
    }

    /// The remote control address of kitty `pid`, from a child's environment.
    fn listen_on(pid: i32) -> Option<String> {
        std::fs::read_dir("/proc")
            .ok()?
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter(|child| {
                std::fs::read_to_string(format!("/proc/{child}/stat"))
                    .ok()
                    .and_then(|stat| parent_in(&stat))
                    == Some(pid)
            })
            .find_map(|child| listen_on_in(&std::fs::read(format!("/proc/{child}/environ")).ok()?))
    }

    /// Runs `program` with `args`; its standard output when it exits successfully in time.
    fn run(program: &str, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
        let mut command = Command::new(program);
        command.args(args);
        run_command(command, timeout)
    }

    /// Runs `command`; its standard output when it exits successfully in time.
    pub fn run_command(mut command: Command, timeout: Duration) -> Option<Vec<u8>> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut out = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut answer = Vec::new();
            (&mut out)
                .take(LARGEST_ANSWER)
                .read_to_end(&mut answer)
                .ok()
                .map(|_| answer)
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        let answer = reader.join().ok()??;
        status.success().then_some(answer)
    }

    /// kitty's tabs, each kitty process asked over the address its children were given.
    pub struct KittyTabs {
        /// kitty pid -> its address, or when one was last looked for in vain.
        addresses: Mutex<HashMap<i32, Result<String, Instant>>>,
    }

    impl Default for KittyTabs {
        fn default() -> Self {
            Self::new()
        }
    }

    impl KittyTabs {
        /// No kitty known yet.
        pub fn new() -> KittyTabs {
            KittyTabs {
                addresses: Mutex::new(HashMap::new()),
            }
        }

        /// The remote control address of kitty `pid`, looked for again after a backoff.
        fn address(&self, pid: i32) -> Option<String> {
            if let Some(known) = lock(&self.addresses).get(&pid) {
                match known {
                    Ok(address) => return Some(address.clone()),
                    Err(when) if when.elapsed() < KITTY_BACKOFF => return None,
                    Err(_) => {}
                }
            }
            let found = listen_on(pid);
            let entry = found.clone().ok_or_else(Instant::now);
            lock(&self.addresses).insert(pid, entry);
            found
        }

        /// `kitty @ --to <address> <args>` for the kitty owning `window`.
        fn ask(&self, window: &WindowInfo, args: &[&str]) -> Option<Vec<u8>> {
            let address = self.address(window.pid)?;
            let program = std::fs::read_link(format!("/proc/{}/exe", window.pid))
                .ok()
                .and_then(|exe| exe.to_str().map(str::to_string))
                .filter(|exe| exe.ends_with("/kitty"))
                .unwrap_or_else(|| "kitty".to_string());
            let mut full = vec!["@", "--to", address.as_str()];
            full.extend_from_slice(args);
            let answer = run(&program, &full, KITTY_TIMEOUT);
            if answer.is_none() {
                // kitty restarted or stopped listening: look for the address again.
                lock(&self.addresses).remove(&window.pid);
            }
            answer
        }
    }

    impl TabSource for KittyTabs {
        fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
            parse_ls(&self.ask(window, &["ls"])?, window)
        }

        fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
            let Some(list) = self.tabs(window) else {
                return false;
            };
            let Some(at) = pick(&list, tab) else {
                return false;
            };
            let target = format!("id:{}", list.tabs[at].id);
            self.ask(window, &["focus-tab", "--match", &target])
                .is_some()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{Rect, WindowShares};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Windows on a table, each app known by its bundle identifier per pid.
    #[derive(Default)]
    struct Windows {
        windows: Mutex<Vec<WindowInfo>>,
        apps: HashMap<i32, String>,
        raised: Mutex<Vec<u32>>,
    }

    impl WindowSystem for Windows {
        fn list(&self) -> Vec<WindowInfo> {
            lock(&self.windows).clone()
        }
        fn window(&self, id: u32) -> Option<WindowInfo> {
            lock(&self.windows).iter().find(|w| w.id == id).cloned()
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
        fn raise(&self, window: &WindowInfo) -> bool {
            lock(&self.raised).push(window.id);
            true
        }
        fn app_id(&self, window: &WindowInfo) -> Option<String> {
            self.apps.get(&window.pid).cloned()
        }
    }

    fn window(id: u32, pid: i32, on_screen: bool) -> WindowInfo {
        WindowInfo {
            id,
            pid,
            app: "Terminal".into(),
            title: String::new(),
            frame: Rect::new(0.0, 39.0, 800.0, 600.0),
            display: 1,
            on_screen,
        }
    }

    const TERMINAL: i32 = 42;
    const EDITOR: i32 = 43;

    fn windows(list: Vec<WindowInfo>) -> Arc<Windows> {
        Arc::new(Windows {
            windows: Mutex::new(list),
            apps: HashMap::from([
                (TERMINAL, "com.apple.Terminal".to_string()),
                (EDITOR, "com.example.editor".to_string()),
            ]),
            ..Windows::default()
        })
    }

    /// Tabs on a table. With `native`, each tab is window `100 + index`, and selecting one
    /// puts it on screen in place of the others.
    struct FakeTabs {
        titles: Mutex<Vec<String>>,
        selected: Mutex<usize>,
        system: Arc<Windows>,
        native: bool,
        broken: AtomicBool,
        selects: AtomicUsize,
    }

    impl FakeTabs {
        fn new(system: Arc<Windows>, titles: &[&str], native: bool) -> Arc<FakeTabs> {
            Arc::new(FakeTabs {
                titles: Mutex::new(titles.iter().map(|t| t.to_string()).collect()),
                selected: Mutex::new(0),
                system,
                native,
                broken: AtomicBool::new(false),
                selects: AtomicUsize::new(0),
            })
        }
    }

    impl TabSource for FakeTabs {
        fn tabs(&self, _window: &WindowInfo) -> Option<TabList> {
            if self.broken.load(Ordering::SeqCst) {
                return None;
            }
            let selected = *lock(&self.selected);
            Some(TabList {
                tabs: lock(&self.titles)
                    .iter()
                    .enumerate()
                    .map(|(at, title)| Tab {
                        id: at.to_string(),
                        title: title.clone(),
                        selected: at == selected,
                    })
                    .collect(),
            })
        }

        fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
            let Some(list) = self.tabs(window) else {
                return false;
            };
            let Some(at) = pick(&list, tab) else {
                return false;
            };
            self.selects.fetch_add(1, Ordering::SeqCst);
            *lock(&self.selected) = at;
            if self.native {
                for w in lock(&self.system.windows).iter_mut() {
                    w.on_screen = w.id == 100 + at as u32;
                }
            }
            true
        }
    }

    /// A watch over `system` and `source`, with session "s" sharing what `shared` holds, and
    /// the messages it posts.
    struct Rig {
        watch: Arc<TabWatch>,
        shared: Arc<Mutex<Option<Option<u32>>>>,
        posted: Arc<Mutex<Vec<String>>>,
        source: Arc<FakeTabs>,
        system: Arc<Windows>,
    }

    fn rig(system: Arc<Windows>, source: Arc<FakeTabs>, first: u32) -> Rig {
        let shares = WindowShares::new(system.clone(), Duration::ZERO);
        let shared = Arc::new(Mutex::new(Some(Some(first))));
        let posted = Arc::new(Mutex::new(Vec::new()));
        let terminals = Terminals::new(system.clone(), Some(source.clone()));
        let (held, sent) = (shared.clone(), posted.clone());
        let hooks = TabHooks {
            shared: Box::new(move |_session, follow| {
                let id = (*lock(&held))?;
                let Some(id) = id else {
                    return Some(None);
                };
                // The session follows a tab switched to, as the media engine does.
                let now = shares.current(id)?;
                if follow {
                    *lock(&held) = Some(Some(now.id));
                }
                Some(Some(now))
            }),
            post: Box::new(move |_session, text| {
                lock(&sent).push(text.to_string());
                true
            }),
        };
        let watch = TabWatch::new(terminals, hooks, None);
        watch.watch("s");
        Rig {
            watch,
            shared,
            posted,
            source,
            system,
        }
    }

    fn take(posted: &Mutex<Vec<String>>) -> Vec<String> {
        std::mem::take(&mut *lock(posted))
    }

    #[test]
    fn the_tabs_are_sent_once_and_again_on_each_change() {
        let system = windows(vec![window(7, TERMINAL, true)]);
        let source = FakeTabs::new(system.clone(), &["⠂ claude", "zsh"], false);
        let rig = rig(system, source, 7);
        rig.watch.tick();
        assert_eq!(
            take(&rig.posted),
            vec![
                r#"{"type":"window","state":"tabs","window":"7","tabs":[{"id":"0","title":"⠂ claude","selected":true},{"id":"1","title":"zsh","selected":false}]}"#
            ]
        );
        rig.watch.tick();
        assert!(take(&rig.posted).is_empty());
        // A title changes while a program runs.
        lock(&rig.source.titles)[0] = "✳ claude".into();
        rig.watch.tick();
        assert!(take(&rig.posted)[0].contains("✳ claude"));
        // The selection changes on the Mac.
        *lock(&rig.source.selected) = 1;
        rig.watch.tick();
        assert!(take(&rig.posted)[0].contains(r#""title":"zsh","selected":true"#));
        // A tab is opened.
        lock(&rig.source.titles).push("logs".into());
        rig.watch.tick();
        assert!(take(&rig.posted)[0].contains("logs"));
    }

    #[test]
    fn a_window_of_another_app_shows_no_tabs_and_sends_nothing() {
        let system = windows(vec![window(7, EDITOR, true)]);
        let source = FakeTabs::new(system.clone(), &["a", "b"], false);
        let rig = rig(system, source, 7);
        rig.watch.tick();
        assert!(take(&rig.posted).is_empty());
        assert_eq!(
            rig.watch.switch(
                "s",
                &TabRef {
                    id: "1".into(),
                    title: None
                }
            ),
            Err(TabError::NoTabs)
        );
        assert_eq!(rig.source.selects.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_terminal_without_a_source_shows_no_tabs() {
        let system = windows(vec![window(7, TERMINAL, true)]);
        let terminals = Terminals::new(system.clone(), None);
        assert!(terminals.tabs(&window(7, TERMINAL, true)).is_none());
        // Its own source registered, it has tabs.
        let mut terminals = terminals;
        terminals.register("com.apple.Terminal", FakeTabs::new(system, &["a"], false));
        assert_eq!(
            terminals
                .tabs(&window(7, TERMINAL, true))
                .unwrap()
                .tabs
                .len(),
            1
        );
    }

    #[test]
    fn a_source_that_fails_clears_the_strip_and_comes_back() {
        let system = windows(vec![window(7, TERMINAL, true)]);
        let source = FakeTabs::new(system.clone(), &["a", "b"], false);
        let rig = rig(system, source, 7);
        rig.watch.tick();
        assert_eq!(take(&rig.posted).len(), 1);
        rig.source.broken.store(true, Ordering::SeqCst);
        rig.watch.tick();
        assert_eq!(
            take(&rig.posted),
            vec![r#"{"type":"window","state":"tabs","window":"7","tabs":[]}"#]
        );
        rig.watch.tick();
        assert!(take(&rig.posted).is_empty());
        rig.source.broken.store(false, Ordering::SeqCst);
        rig.watch.tick();
        assert_eq!(take(&rig.posted).len(), 1);
    }

    #[test]
    fn a_whole_display_or_an_ended_session_stops_the_watch() {
        let system = windows(vec![window(7, TERMINAL, true)]);
        let source = FakeTabs::new(system.clone(), &["a", "b"], false);
        let rig = rig(system, source, 7);
        rig.watch.tick();
        take(&rig.posted);
        *lock(&rig.shared) = Some(None);
        rig.watch.tick();
        assert_eq!(
            take(&rig.posted),
            vec![r#"{"type":"window","state":"tabs","window":"7","tabs":[]}"#]
        );
        assert!(lock(&rig.watch.state).sessions.is_empty());
        // Watched again, then the session ends: dropped without a word.
        rig.watch.watch("s");
        *lock(&rig.shared) = None;
        rig.watch.tick();
        assert!(take(&rig.posted).is_empty());
        assert!(lock(&rig.watch.state).sessions.is_empty());
    }

    #[test]
    fn a_switch_selects_raises_and_answers_the_fresh_list() {
        let system = windows(vec![window(7, TERMINAL, true)]);
        let source = FakeTabs::new(system.clone(), &["a", "b", "c"], false);
        let rig = rig(system, source, 7);
        rig.watch.tick();
        take(&rig.posted);
        let (now, list) = rig
            .watch
            .switch(
                "s",
                &TabRef {
                    id: "2".into(),
                    title: Some("c".into()),
                },
            )
            .unwrap();
        assert_eq!(now.id, 7);
        assert!(list.tabs[2].selected);
        assert_eq!(*lock(&rig.system.raised), vec![7]);
        // The answer counts as sent: the next read finds nothing new.
        rig.watch.tick();
        assert!(take(&rig.posted).is_empty());
        // The tab shown already is only brought forward.
        rig.watch
            .switch(
                "s",
                &TabRef {
                    id: "2".into(),
                    title: None,
                },
            )
            .unwrap();
        assert_eq!(rig.source.selects.load(Ordering::SeqCst), 1);
        assert_eq!(
            rig.watch.switch(
                "s",
                &TabRef {
                    id: "9".into(),
                    title: None
                }
            ),
            Err(TabError::NoSuchTab)
        );
    }

    #[test]
    fn a_native_tab_switch_follows_the_share_to_the_new_window() {
        let system = windows(vec![
            window(100, TERMINAL, true),
            window(101, TERMINAL, false),
            window(102, TERMINAL, false),
        ]);
        let source = FakeTabs::new(system.clone(), &["one", "two", "three"], true);
        let rig = rig(system, source, 100);
        let (now, list) = rig
            .watch
            .switch(
                "s",
                &TabRef {
                    id: "1".into(),
                    title: Some("two".into()),
                },
            )
            .unwrap();
        assert_eq!(now.id, 101);
        assert_eq!(*lock(&rig.shared), Some(Some(101)));
        assert!(list.tabs[1].selected);
        // The new tab's window is raised, never the old one.
        assert_eq!(*lock(&rig.system.raised), vec![101]);
        rig.watch.tick();
        assert!(take(&rig.posted).is_empty());
    }

    #[test]
    fn a_switch_without_a_window_or_session_says_so() {
        let system = windows(vec![window(7, TERMINAL, true)]);
        let source = FakeTabs::new(system.clone(), &["a", "b"], false);
        let rig = rig(system, source, 7);
        let tab = TabRef {
            id: "1".into(),
            title: None,
        };
        *lock(&rig.shared) = Some(None);
        assert_eq!(rig.watch.switch("s", &tab), Err(TabError::NoWindow));
        *lock(&rig.shared) = None;
        assert_eq!(rig.watch.switch("s", &tab), Err(TabError::SessionGone));
    }

    #[test]
    fn a_tab_is_picked_by_place_unless_its_title_moved_elsewhere() {
        let list = TabList {
            tabs: ["⠂ claude", "zsh", "logs"]
                .iter()
                .enumerate()
                .map(|(at, title)| Tab {
                    id: at.to_string(),
                    title: title.to_string(),
                    selected: false,
                })
                .collect(),
        };
        let by = |id: &str, title: Option<&str>| {
            pick(
                &list,
                &TabRef {
                    id: id.into(),
                    title: title.map(Into::into),
                },
            )
        };
        assert_eq!(by("1", None), Some(1));
        assert_eq!(by("1", Some("zsh")), Some(1));
        // A spinner changed the title: the place holds.
        assert_eq!(by("0", Some("⠄ claude")), Some(0));
        // A tab was closed before it: the title is found where it went.
        assert_eq!(by("2", Some("zsh")), Some(1));
        assert_eq!(by("7", Some("logs")), Some(2));
        assert_eq!(by("7", None), None);
    }

    #[test]
    fn lists_are_tidied() {
        let tab = |title: &str, selected| Tab {
            id: "0".into(),
            title: title.into(),
            selected,
        };
        let list = tidy(Some(TabList {
            tabs: vec![tab("  a\tb\n", true), tab(&"x".repeat(500), true)],
        }))
        .unwrap();
        assert_eq!(list.tabs[0].title, "a b");
        assert_eq!(list.tabs[1].title.chars().count(), LONGEST_TITLE);
        assert!(!list.tabs[1].selected);
        assert!(tidy(Some(TabList::default())).is_none());
        let many = TabList {
            tabs: (0..100).map(|_| tab("t", false)).collect(),
        };
        assert_eq!(tidy(Some(many)).unwrap().tabs.len(), MOST_TABS);
    }

    #[test]
    fn switch_requests_are_read() {
        let body = polter_json::object! { "tab" => "2", "title" => "zsh" };
        assert_eq!(
            read_tab_ref(&body),
            Some(TabRef {
                id: "2".into(),
                title: Some("zsh".into())
            })
        );
        assert_eq!(read_tab_ref(&polter_json::object! { "tab" => " " }), None);
        assert_eq!(read_tab_ref(&Object::new()), None);
    }

    #[test]
    fn the_terminal_list_names_each_app_once() {
        assert!(is_terminal("com.apple.Terminal"));
        assert!(is_terminal(NYX_APP));
        assert!(!is_terminal("com.apple.Safari"));
        let mut ids: Vec<&str> = TERMINAL_APPS.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), TERMINAL_APPS.len());
    }

    #[test]
    fn the_first_source_that_reads_a_window_serves_it() {
        let system = windows(vec![window(1, TERMINAL, true)]);
        let none = FakeTabs::new(system.clone(), &[], false);
        none.broken.store(true, Ordering::SeqCst);
        let some = FakeTabs::new(system.clone(), &["a", "b"], false);
        let later = FakeTabs::new(system, &["c"], false);
        let first = FirstOf(vec![none.clone(), some.clone(), later.clone()]);
        let win = window(1, TERMINAL, true);
        assert_eq!(first.tabs(&win), some.tabs(&win));
        let tab = TabRef {
            id: "1".into(),
            title: None,
        };
        assert!(first.select(&win, &tab));
        assert_eq!(some.selects.load(Ordering::SeqCst), 1);
        assert_eq!(later.selects.load(Ordering::SeqCst), 0);
        assert!(FirstOf(vec![none]).tabs(&win).is_none());
    }

    /// Lists the tabs of every terminal window of this X11 or Sway session and, with
    /// `POLTER_TAB_SWITCH=<window id>:<tab id>`, first switches one; with
    /// `POLTER_TAB_SOURCE=atspi`, only over AT-SPI. Run by hand:
    /// `cargo test --lib live_terminal_tabs -- --ignored --nocapture`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn live_terminal_tabs() {
        let system = crate::window::live().expect("an X11 or Sway session");
        let terminals = match std::env::var("POLTER_TAB_SOURCE").as_deref() {
            Ok("atspi") => Terminals::new(system.clone(), Some(Arc::new(atspi::AtspiTabs::new()))),
            _ => Terminals::live(system.clone()),
        };
        if let Ok(switch) = std::env::var("POLTER_TAB_SWITCH") {
            let (id, tab) = switch.split_once(':').expect("<window id>:<tab id>");
            let window = system.window(id.parse().unwrap()).expect("the window");
            let source = terminals.source(&window).expect("a terminal");
            let tab = TabRef {
                id: tab.to_string(),
                title: None,
            };
            println!("switched: {}", source.select(&window, &tab));
            std::thread::sleep(Duration::from_millis(300));
        }
        for window in system.list() {
            let app = system.app_id(&window).unwrap_or_default();
            if is_terminal(&app) {
                println!("{} {app} {:?}", window.id, terminals.tabs(&window));
            }
        }
    }

    #[cfg(target_os = "linux")]
    mod kitty_remote {
        use super::super::kitty::*;
        use super::super::{is_terminal, Tab, KITTY_APP};
        use crate::window::{Rect, WindowInfo};

        /// The window with X11 id `id` (`0` on Wayland) and title `title`.
        fn shared(id: u32, title: &str) -> WindowInfo {
            WindowInfo {
                id,
                pid: 432,
                app: "kitty".into(),
                title: title.into(),
                frame: Rect::new(0.0, 0.0, 800.0, 600.0),
                display: 1,
                on_screen: true,
            }
        }

        /// `kitty @ ls` of kitty 0.21 with two tabs, the first one shown (cut short).
        const LS_0_21: &str = r#"[
  {
    "id": 1,
    "is_focused": true,
    "platform_window_id": 4194317,
    "tabs": [
      {
        "active_window_history": [1],
        "id": 1,
        "is_focused": true,
        "layout": "fat",
        "title": "sh",
        "windows": [{"cmdline": ["sh"], "env": {"KITTY_WINDOW_ID": "1"}, "id": 1, "is_focused": true, "pid": 432, "title": "sh"}]
      },
      {
        "active_window_history": [2],
        "id": 2,
        "is_focused": false,
        "layout": "fat",
        "title": "second",
        "windows": [{"cmdline": ["/usr/bin/sh"], "env": {"KITTY_WINDOW_ID": "2"}, "id": 2, "is_focused": false, "pid": 438, "title": "sh"}]
      }
    ],
    "wm_class": "kitty",
    "wm_name": "kitty"
  }
]"#;

        /// Two OS windows of a newer kitty, which marks the active tab of each.
        const LS_ACTIVE: &str = r#"[
  {"id": 1, "is_active": false, "is_focused": false, "platform_window_id": 100,
   "tabs": [{"id": 1, "is_active": true, "is_focused": false, "title": "one"}]},
  {"id": 2, "is_active": true, "is_focused": true, "platform_window_id": 200,
   "tabs": [{"id": 3, "is_active": false, "is_focused": false, "title": "vim"},
            {"id": 7, "is_active": true, "is_focused": true, "title": "htop"}]}
]"#;

        fn tab(id: &str, title: &str, selected: bool) -> Tab {
            Tab {
                id: id.into(),
                title: title.into(),
                selected,
            }
        }

        #[test]
        fn the_tabs_of_the_shared_window_are_read_from_ls() {
            let list = parse_ls(LS_0_21.as_bytes(), &shared(4194317, "")).unwrap();
            assert_eq!(
                list.tabs,
                vec![tab("1", "sh", true), tab("2", "second", false)]
            );
            let list = parse_ls(LS_ACTIVE.as_bytes(), &shared(100, "")).unwrap();
            assert_eq!(list.tabs, vec![tab("1", "one", true)]);
            let list = parse_ls(LS_ACTIVE.as_bytes(), &shared(200, "")).unwrap();
            assert_eq!(
                list.tabs,
                vec![tab("3", "vim", false), tab("7", "htop", true)]
            );
        }

        #[test]
        fn another_window_or_an_unreadable_answer_has_no_tabs() {
            assert!(parse_ls(LS_0_21.as_bytes(), &shared(99, "")).is_none());
            assert!(parse_ls(b"", &shared(4194317, "")).is_none());
            assert!(parse_ls(b"{\"tabs\": []}", &shared(4194317, "")).is_none());
            assert!(parse_ls(
                br#"[{"platform_window_id": 5, "tabs": []}]"#,
                &shared(5, "")
            )
            .is_none());
        }

        /// Two OS windows of kitty 0.42 on Wayland, which knows no platform ids.
        const LS_WAYLAND: &str = r#"[
  {"id": 1, "is_active": true, "is_focused": true, "platform_window_id": null,
   "tabs": [{"id": 1, "is_active": false, "title": "vim"},
            {"id": 2, "is_active": true, "title": "~/src",
             "windows": [{"id": 2, "is_active": false, "title": "make"},
                         {"id": 4, "is_active": true, "title": "~/src"}]}]},
  {"id": 2, "is_active": false, "is_focused": false, "platform_window_id": null,
   "tabs": [{"id": 3, "is_active": true, "title": "htop"}]}
]"#;

        #[test]
        fn on_wayland_the_window_is_found_by_its_title() {
            let list = parse_ls(LS_WAYLAND.as_bytes(), &shared(91_234_567, "~/src")).unwrap();
            assert_eq!(
                list.tabs,
                vec![tab("1", "vim", false), tab("2", "~/src", true)]
            );
            let list = parse_ls(LS_WAYLAND.as_bytes(), &shared(5, "htop")).unwrap();
            assert_eq!(list.tabs, vec![tab("3", "htop", true)]);
            // A tab named by hand: its active window's title is the OS window's.
            let named = LS_WAYLAND.replace("\"title\": \"~/src\",", "\"title\": \"build\",");
            let list = parse_ls(named.as_bytes(), &shared(5, "~/src")).unwrap();
            assert_eq!(list.tabs[1], tab("2", "build", true));
            // No title fits, or two fit alike.
            assert!(parse_ls(LS_WAYLAND.as_bytes(), &shared(5, "make")).is_none());
            let twice = LS_WAYLAND.replace("\"htop\"", "\"~/src\"");
            assert!(parse_ls(twice.as_bytes(), &shared(5, "~/src")).is_none());
            // A single OS window needs no title.
            let one = r#"[{"platform_window_id": null, "tabs": [{"id": 4, "is_active": true, "title": "a"}]}]"#;
            assert!(parse_ls(one.as_bytes(), &shared(5, "renamed")).is_some());
            // On X11 a window that is not listed is never taken for another.
            assert!(parse_ls(LS_ACTIVE.as_bytes(), &shared(300, "one")).is_none());
        }

        #[test]
        fn the_address_comes_from_the_environment() {
            let environ = b"HOME=/root\0KITTY_WINDOW_ID=1\0KITTY_LISTEN_ON=unix:/tmp/kit\0";
            assert_eq!(listen_on_in(environ).as_deref(), Some("unix:/tmp/kit"));
            assert_eq!(listen_on_in(b"KITTY_LISTEN_ON=\0"), None);
            assert_eq!(listen_on_in(b"XKITTY_LISTEN_ON=a\0"), None);
            assert_eq!(listen_on_in(b""), None);
        }

        #[test]
        fn the_parent_follows_the_command_name() {
            assert_eq!(parent_in("432 (sh) S 403 432 432 0"), Some(403));
            assert_eq!(parent_in("9 (a) b (c) R 1 9"), Some(1));
            assert_eq!(parent_in("9 (sh"), None);
        }

        #[test]
        fn x11_terminals_are_known_by_their_class() {
            for class in [
                KITTY_APP,
                "org.wezfurlong.wezterm",
                "XTerm",
                "Gnome-terminal",
            ] {
                assert!(is_terminal(class), "{class}");
            }
            assert!(!is_terminal("xterm"));
            assert!(!is_terminal("firefox"));
        }
    }

    #[cfg(unix)]
    mod nyx_socket {
        use super::super::nyx::*;
        use super::super::{TabRef, TabSource};
        use super::window;
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;
        use std::path::PathBuf;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        #[test]
        fn the_tabs_of_one_window_are_read_in_order() {
            let answer = "ok\n7\t1\t0\tzsh\n9\t0\t1\tother\n7\t0\t1\t✳ Claude — 日本語 🚀\n7\t2\t0\ttitle\twith tab\n";
            let list = parse_tabs(answer, 7).unwrap();
            let titles: Vec<&str> = list.tabs.iter().map(|t| t.title.as_str()).collect();
            assert_eq!(titles, ["✳ Claude — 日本語 🚀", "zsh", "title\twith tab"]);
            assert_eq!(list.tabs[0].id, "0");
            assert!(list.tabs[0].selected && !list.tabs[1].selected);
            assert_eq!(parse_tabs(answer, 9).unwrap().tabs.len(), 1);
            assert!(parse_tabs(answer, 8).is_none());
            assert!(parse_tabs("ok\r\n7\t0\t1\ta\r\n", 7).is_some());
        }

        #[test]
        fn answers_that_do_not_read_are_no_tabs() {
            for answer in [
                "",
                "error unknown request\n",
                "ok",
                "ok\n",
                "ok\nwin\t0\t1\ta\n",
                "ok\n7\tx\t1\ta\n",
                "ok\n7\t0\tyes\ta\n",
                "ok\n7\t0\t1\n",
                "ok\n-7\t0\t1\ta\n",
                "OK\n7\t0\t1\ta\n",
            ] {
                assert!(parse_tabs(answer, 7).is_none(), "{answer:?}");
            }
            assert!(is_ok("ok\n") && is_ok("ok") && !is_ok("error no such tab\n"));
        }

        /// A socket in a fresh folder, served by `answer` for each request (`None`: the
        /// connection is closed without a word); the requests received.
        fn serve(
            name: &str,
            answer: impl Fn(&str) -> Option<String> + Send + 'static,
        ) -> (PathBuf, Arc<Mutex<Vec<String>>>) {
            let dir =
                std::env::temp_dir().join(format!("polter-nyx-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("nyx.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { return };
                    let mut request = String::new();
                    let _ = stream.read_to_string(&mut request);
                    log.lock().unwrap().push(request.clone());
                    if let Some(reply) = answer(&request) {
                        let _ = stream.write_all(reply.as_bytes());
                    }
                }
            });
            (path, seen)
        }

        fn client(path: PathBuf) -> NyxTabs {
            NyxTabs::new(path, Duration::from_millis(300), Duration::from_secs(60))
        }

        #[test]
        fn tabs_are_listed_and_selected_over_the_socket() {
            let selected = Arc::new(Mutex::new(0usize));
            let state = selected.clone();
            let (path, seen) = serve("list", move |request| {
                if request == "nyx 1 tabs\n" {
                    let at = *state.lock().unwrap();
                    let line =
                        |i: usize, title: &str| format!("7\t{i}\t{}\t{title}\n", u8::from(at == i));
                    return Some(format!("ok\n{}{}", line(0, "claude"), line(1, "zsh")));
                }
                let index = request.strip_prefix("nyx 1 tab 7 ")?.trim().parse().ok()?;
                *state.lock().unwrap() = index;
                Some("ok\n".into())
            });
            let nyx = client(path.clone());
            let shared = window(7, 1, true);
            assert!(nyx.tabs(&shared).unwrap().tabs[0].selected);
            assert!(nyx.select(
                &shared,
                &TabRef {
                    id: "1".into(),
                    title: Some("zsh".into())
                }
            ));
            assert_eq!(*selected.lock().unwrap(), 1);
            assert!(nyx.tabs(&shared).unwrap().tabs[1].selected);
            assert!(seen
                .lock()
                .unwrap()
                .contains(&"nyx 1 tab 7 1\n".to_string()));
            // Another window of Nyx has no tabs listed.
            assert!(nyx.tabs(&window(8, 1, true)).is_none());
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }

        #[test]
        fn an_older_nyx_or_a_silent_one_has_no_tabs() {
            let (path, _) = serve("old", |_| Some("error unknown request\n".into()));
            let nyx = client(path.clone());
            assert!(nyx.tabs(&window(7, 1, true)).is_none());
            assert!(!nyx.select(
                &window(7, 1, true),
                &TabRef {
                    id: "0".into(),
                    title: None
                }
            ));
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
            let (path, _) = serve("closes", |_| None);
            assert!(client(path.clone()).tabs(&window(7, 1, true)).is_none());
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }

        #[test]
        fn a_slow_answer_times_out() {
            let dir = std::env::temp_dir().join(format!("polter-nyx-{}-slow", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("nyx.sock");
            let listener = UnixListener::bind(&path).unwrap();
            std::thread::spawn(move || {
                let held: Vec<_> = listener.incoming().take(1).collect();
                std::thread::sleep(Duration::from_secs(2));
                drop(held);
            });
            let started = std::time::Instant::now();
            assert!(client(path).ask("nyx 1 tabs\n").is_none());
            assert!(started.elapsed() < Duration::from_millis(1500));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn the_socket_follows_the_platform() {
            let env = |vars: &'static [(&'static str, &'static str)]| {
                move |name: &str| {
                    vars.iter()
                        .find(|(k, _)| *k == name)
                        .map(|(_, v)| std::ffi::OsString::from(v))
                }
            };
            let all = env(&[
                ("HOME", "/home/me"),
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("XDG_DATA_HOME", "/home/me/data"),
            ]);
            if cfg!(target_os = "macos") {
                assert_eq!(
                    socket_path(all),
                    Some(PathBuf::from(
                        "/home/me/Library/Application Support/Nyx/nyx.sock"
                    ))
                );
                assert_eq!(socket_path(env(&[("HOME", "")])), None);
                return;
            }
            assert_eq!(
                socket_path(all),
                Some(PathBuf::from("/run/user/1000/nyx/nyx.sock"))
            );
            // No runtime folder: the data folder, by default under the home folder.
            let data = env(&[("HOME", "/home/me"), ("XDG_DATA_HOME", "/home/me/data")]);
            assert_eq!(
                socket_path(data),
                Some(PathBuf::from("/home/me/data/Nyx/nyx.sock"))
            );
            let home = env(&[("HOME", "/home/me"), ("XDG_RUNTIME_DIR", "run")]);
            assert_eq!(
                socket_path(home),
                Some(PathBuf::from("/home/me/.local/share/Nyx/nyx.sock"))
            );
            assert_eq!(socket_path(env(&[("HOME", "")])), None);
        }

        #[test]
        fn a_lone_window_is_taken_for_the_shared_one_only_when_asked() {
            let (path, _) = serve("lone", |request| {
                let answer = match request {
                    "nyx 1 tabs\n" => "ok\n7\t0\t1\tclaude\n7\t1\t0\tzsh\n",
                    "nyx 1 tab 7 1\n" => "ok\n",
                    _ => "error\n",
                };
                Some(answer.into())
            });
            // A number the host made up (a Wayland window).
            let shared = window(91_234_567, 1, true);
            assert!(client(path.clone()).tabs(&shared).is_none());
            let nyx = client(path.clone()).lone_window();
            assert_eq!(nyx.tabs(&shared).unwrap().tabs.len(), 2);
            let zsh = TabRef {
                id: "1".into(),
                title: None,
            };
            assert!(nyx.select(&shared, &zsh));
            assert_eq!(
                window_numbers("ok\n7\t0\t1\ta\n9\t0\t1\tb\n7\t1\t0\tc\n"),
                [7, 9]
            );
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }

        #[test]
        fn a_missing_socket_is_not_asked_again_for_a_while() {
            let dir =
                std::env::temp_dir().join(format!("polter-nyx-{}-missing", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("nyx.sock");
            let nyx = client(path.clone());
            assert!(nyx.ask("nyx 1 tabs\n").is_none());
            // The socket appears, but the client waits out its back-off first.
            let listener = UnixListener::bind(&path).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert!(nyx.ask("nyx 1 tabs\n").is_none());
            assert!(listener.accept().is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
