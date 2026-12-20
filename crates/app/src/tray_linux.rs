//! The tray icon of the Linux host, the counterpart of the macOS status item: a
//! StatusNotifierItem at `/StatusNotifierItem` and its `com.canonical.dbusmenu` menu at
//! `/MenuBar` on the session bus. The menu shows the host's state, copies the share links,
//! opens the hub page, turns Direct Network and start at login on and off, lists the tailnet's
//! computers to open or wake, and quits the host.
//!
//! It runs on its own thread and reads the same state `/api/status` and `/api/peers` report,
//! through the host's own functions. Without a session bus it does nothing; without a
//! StatusNotifierWatcher (GNOME without the AppIndicator extension) it waits for one to appear.

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use polter_brand::APP_NAME;
use polter_json::Object;
use polter_net::tailnet;
use polter_portal::dbus::{Bus, Incoming, Message, Value, NAME_DO_NOT_QUEUE, NO_REPLY_EXPECTED};

use crate::host::Host;
use crate::server::ApiCall;

/// The language tables of the macOS app, shared as they are.
#[path = "../../ui/src/strings.rs"]
#[allow(dead_code)]
mod ui_strings;

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const MENU_IFACE: &str = "com.canonical.dbusmenu";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// How often the menu and icon are brought up to date when nothing asks sooner.
const REFRESH: Duration = Duration::from_secs(3);
/// Sides of the icon pixmaps sent, in pixels.
const ICON_SIZES: [u32; 5] = [16, 22, 24, 32, 48];
/// Longest problem text shown in a menu row.
const ROW_TEXT_LIMIT: usize = 90;
/// Set to `0` to run the host without a tray icon.
pub const TRAY_VARIABLE: &str = "POLTER_TRAY";

/// Starts the tray icon on its own thread; returns at once. Problems end the thread quietly.
pub fn start(host: Arc<Host>) {
    if std::env::var(TRAY_VARIABLE).is_ok_and(|v| v == "0") {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || run(host));
}

enum Event {
    Bus(Box<Incoming>),
    /// Something changed: read the host's state again now.
    Refresh,
}

fn run(host: Arc<Host>) {
    let (tx, rx) = mpsc::channel();
    let bus_tx = tx.clone();
    let Ok(bus) = Bus::session(Box::new(move |m| {
        let _ = bus_tx.send(Event::Bus(Box::new(m)));
    })) else {
        return;
    };
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    if !bus.request_name(&name, NAME_DO_NOT_QUEUE).unwrap_or(false) {
        bus.close();
        return;
    }
    let _ = bus.daemon(
        "AddMatch",
        vec![Value::str(&format!(
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',\
             member='NameOwnerChanged',arg0='{WATCHER}'"
        ))],
    );
    let mut tray = Tray::new(host, bus, name, tx);
    tray.refresh();
    if tray.bus.name_has_owner(WATCHER).unwrap_or(false) {
        tray.register();
    }
    loop {
        let incoming = match rx.recv_timeout(REFRESH) {
            Ok(Event::Bus(incoming)) => *incoming,
            Ok(Event::Refresh) | Err(RecvTimeoutError::Timeout) => {
                tray.refresh();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match incoming {
            Incoming::Call(call) => tray.answer(&call),
            Incoming::Signal(signal) => {
                // A watcher that starts later (or again) does not know about us yet.
                if signal.is("org.freedesktop.DBus", "NameOwnerChanged")
                    && signal.arg(0).and_then(Value::as_str) == Some(WATCHER)
                    && signal
                        .arg(2)
                        .and_then(Value::as_str)
                        .is_some_and(|o| !o.is_empty())
                {
                    tray.register();
                }
            }
            Incoming::Disconnected => return,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Words

/// "Controlling this computer", as the macOS tables say it of a Mac.
const CONTROLLING: [(&str, &str); 9] = [
    ("en", "{name} · Controlling this computer"),
    ("zh-Hans", "{name} · 正在控制此电脑"),
    ("zh-Hant", "{name} · 正在控制此電腦"),
    ("ja", "{name} · このコンピュータを操作中"),
    ("ko", "{name} · 이 컴퓨터 제어 중"),
    ("de", "{name} · Steuert diesen Computer"),
    ("fr", "{name} · Contrôle cet ordinateur"),
    ("es", "{name} · Controlando este equipo"),
    ("pt", "{name} · Controlando este computador"),
];

/// The language of the menu: the first supported one of `LANGUAGE`, `LC_ALL`, `LC_MESSAGES`
/// and `LANG`, else English.
fn system_language() -> &'static str {
    let vars = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"];
    let values: Vec<String> = vars.iter().filter_map(|v| std::env::var(v).ok()).collect();
    language_of(&values)
}

fn language_of(values: &[String]) -> &'static str {
    values
        .iter()
        .flat_map(|v| v.split(':'))
        .find_map(closest_language)
        .unwrap_or("en")
}

/// Maps a locale such as `pt_BR.UTF-8` or `zh_TW` to a language of the tables.
fn closest_language(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_lowercase();
    let base = lower.split(['.', '@']).next().unwrap_or("");
    if base.starts_with("zh") {
        let traditional = ["hant", "_tw", "-tw", "_hk", "-hk", "_mo", "-mo"]
            .iter()
            .any(|m| base.contains(m));
        return Some(if traditional { "zh-Hant" } else { "zh-Hans" });
    }
    let code = base.split(['_', '-']).next().unwrap_or("");
    ["en", "ja", "ko", "de", "fr", "es", "pt"]
        .into_iter()
        .find(|c| *c == code)
}

/// The text of `key` in `lang` (English when missing), with `{app}` and `args` filled in.
fn text(lang: &str, key: &str, args: &[(&str, &str)]) -> String {
    let lookup = |code: &str| -> Option<&'static str> {
        if key == "menu.controlling" {
            return CONTROLLING.iter().find(|(c, _)| *c == code).map(|e| e.1);
        }
        let (_, block) = ui_strings::LANGUAGE_TABLES
            .iter()
            .find(|(c, _)| *c == code)?;
        ui_strings::KEY_LIST
            .split('\n')
            .zip(block.split('\n'))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    };
    let mut out = lookup(lang)
        .or_else(|| lookup("en"))
        .unwrap_or(key)
        .replace("{app}", APP_NAME);
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// One line of at most `ROW_TEXT_LIMIT` characters.
fn row_text(raw: &str) -> String {
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= ROW_TEXT_LIMIT {
        return line;
    }
    let cut: String = line.chars().take(ROW_TEXT_LIMIT - 1).collect();
    format!("{}…", cut.trim_end())
}

// ---------------------------------------------------------------------------------------
// What the menu shows

/// A link to share: the Tailscale link (no label) or a Direct Network address.
#[derive(Debug, Clone, PartialEq)]
struct Link {
    label: Option<String>,
    url: String,
}

/// A computer on the tailnet.
#[derive(Debug, Clone, PartialEq)]
struct Peer {
    name: String,
    url: String,
    online: bool,
    /// It controls this computer now.
    controlling: bool,
}

/// One viewer: over Tailscale or Direct Network, and the picture size sent.
#[derive(Debug, Clone, PartialEq)]
struct Viewer {
    direct: bool,
    size: Option<(i64, i64)>,
}

/// The host's state as the menu needs it.
#[derive(Debug, Clone, Default, PartialEq)]
struct Snapshot {
    connections: usize,
    tailnet: bool,
    tailnet_problem: Option<String>,
    links: Vec<Link>,
    viewers: Vec<Viewer>,
    direct: bool,
    direct_problem: Option<String>,
    peers: Vec<Peer>,
    /// Offline computers that can be woken, by name.
    wakeable: Vec<String>,
    /// Whether the host starts at login; `None` when the user service is not installed.
    login: Option<bool>,
}

impl Snapshot {
    /// Reads the parts of a local `/api/status` answer the menu shows.
    fn from_status(status: &Object, peers: Vec<Peer>, login: Option<bool>) -> Snapshot {
        let mut links = Vec::new();
        if let Some(url) = status.str("url") {
            links.push(Link {
                label: None,
                url: url.to_string(),
            });
        }
        let direct = status.object("direct");
        let direct_on = direct.and_then(|d| d.bool("enabled")) == Some(true);
        if direct_on {
            for address in direct
                .and_then(|d| d.object_array("addresses"))
                .unwrap_or_default()
            {
                if let Some(url) = address.str("shareUrl") {
                    let label = address
                        .str("label")
                        .filter(|l| !l.is_empty())
                        .or(address.str("address"));
                    links.push(Link {
                        label: label.map(str::to_string),
                        url: url.to_string(),
                    });
                }
            }
        }
        let viewers = status
            .object_array("sessions")
            .unwrap_or_default()
            .iter()
            .map(|s| Viewer {
                direct: s.bool("direct") == Some(true),
                size: s.int("width").zip(s.int("height")),
            })
            .collect();
        let wakeable = status
            .object_array("wakeablePeers")
            .unwrap_or_default()
            .iter()
            .filter_map(|p| p.str("name").map(str::to_string))
            .collect();
        Snapshot {
            connections: status.int("connections").unwrap_or(0).max(0) as usize,
            tailnet: status.str("url").is_some(),
            tailnet_problem: status.str("networkError").map(str::to_string),
            links,
            viewers,
            direct: direct_on,
            direct_problem: direct.and_then(|d| d.str("error")).map(str::to_string),
            peers,
            wakeable,
            login,
        }
    }

    fn viewed(&self) -> bool {
        self.connections > 0
    }

    /// The first line of the menu, as on macOS.
    fn headline(&self, lang: &str) -> String {
        if !self.tailnet && self.connections == 0 {
            text(lang, "menu.local", &[])
        } else {
            let count = self.connections.to_string();
            text(lang, "menu.connected", &[("count", &count)])
        }
    }
}

/// What a menu entry does when clicked.
#[derive(Debug, Clone, PartialEq)]
enum Action {
    Copy(String),
    OpenHub,
    Open(String),
    Wake(String),
    Direct(bool),
    Login(bool),
    Quit,
}

/// One menu entry; `id` is its dbusmenu id, given by `number`.
#[derive(Debug, Clone, Default, PartialEq)]
struct Entry {
    id: i32,
    label: String,
    enabled: bool,
    separator: bool,
    toggle: Option<bool>,
    action: Option<Action>,
    children: Vec<Entry>,
}

impl Entry {
    /// A row that only shows text.
    fn row(label: String) -> Entry {
        Entry {
            label,
            ..Entry::default()
        }
    }

    fn item(label: String, action: Action) -> Entry {
        Entry {
            label,
            enabled: true,
            action: Some(action),
            ..Entry::default()
        }
    }

    fn toggle(label: String, on: bool, action: Action) -> Entry {
        Entry {
            toggle: Some(on),
            ..Entry::item(label, action)
        }
    }

    fn separator() -> Entry {
        Entry {
            separator: true,
            ..Entry::default()
        }
    }

    fn submenu(label: String, children: Vec<Entry>) -> Entry {
        Entry {
            label,
            enabled: true,
            children,
            ..Entry::default()
        }
    }
}

/// The menu for `snap`, not numbered yet.
fn build_menu(snap: &Snapshot, lang: &str) -> Vec<Entry> {
    let mut menu = vec![Entry::row(snap.headline(lang))];
    if let Some(problem) = &snap.tailnet_problem {
        menu.push(Entry::row(row_text(problem)));
    }
    menu.push(Entry::separator());
    let copy = text(lang, "share.copyLink", &[]);
    if snap.links.len() == 1 {
        menu.push(Entry::item(copy, Action::Copy(snap.links[0].url.clone())));
    } else {
        for link in &snap.links {
            let label = link.label.as_deref().unwrap_or("Tailscale");
            menu.push(Entry::item(
                format!("{copy} · {label}"),
                Action::Copy(link.url.clone()),
            ));
        }
    }
    if snap.links.is_empty() && snap.tailnet_problem.is_none() {
        menu.push(Entry::row(text(lang, "share.connecting", &[])));
    }
    menu.push(Entry::item(text(lang, "menu.open", &[]), Action::OpenHub));
    if !snap.viewers.is_empty() {
        menu.push(Entry::separator());
        let direct = text(lang, "direct.title", &[]);
        for viewer in &snap.viewers {
            let kind = if viewer.direct {
                direct.as_str()
            } else {
                "Tailscale"
            };
            menu.push(Entry::row(match viewer.size {
                Some((w, h)) => format!("{kind} · {w}×{h}"),
                None => kind.to_string(),
            }));
        }
    }
    menu.push(Entry::separator());
    let mut devices = Vec::new();
    for peer in &snap.peers {
        let wake = !peer.online && snap.wakeable.contains(&peer.name);
        devices.push(if peer.controlling {
            let label = text(lang, "menu.controlling", &[("name", &peer.name)]);
            Entry::item(label, Action::Open(peer.url.clone()))
        } else if peer.online {
            Entry::item(peer.name.clone(), Action::Open(peer.url.clone()))
        } else if wake {
            let label = format!("{} · {}", peer.name, text(lang, "devices.wake", &[]));
            Entry::item(label, Action::Wake(peer.name.clone()))
        } else {
            Entry::row(text(lang, "menu.unavailable", &[("name", &peer.name)]))
        });
    }
    for name in &snap.wakeable {
        if !snap.peers.iter().any(|p| p.name == *name) {
            let label = format!("{name} · {}", text(lang, "devices.wake", &[]));
            devices.push(Entry::item(label, Action::Wake(name.clone())));
        }
    }
    if devices.is_empty() {
        devices.push(Entry::row(text(lang, "menu.noPeers", &[])));
    }
    menu.push(Entry::submenu(text(lang, "devices.title", &[]), devices));
    menu.push(Entry::separator());
    menu.push(Entry::toggle(
        text(lang, "direct.title", &[]),
        snap.direct,
        Action::Direct(!snap.direct),
    ));
    if let Some(problem) = &snap.direct_problem {
        menu.push(Entry::row(row_text(problem)));
    }
    if let Some(on) = snap.login {
        menu.push(Entry::toggle(
            text(lang, "footer.launchAtLogin", &[]),
            on,
            Action::Login(!on),
        ));
    }
    menu.push(Entry::separator());
    menu.push(Entry::item(text(lang, "menu.quit", &[]), Action::Quit));
    menu
}

/// Hands out dbusmenu ids that stay with an entry while the menu changes around it, so a
/// click the tray sends for an older layout still reaches what the user saw.
#[derive(Debug, Default)]
struct MenuIds {
    known: HashMap<String, i32>,
    last: i32,
}

impl MenuIds {
    fn id(&mut self, key: String) -> i32 {
        let last = &mut self.last;
        *self.known.entry(key).or_insert_with(|| {
            *last += 1;
            *last
        })
    }
}

/// What makes an entry the same one in the next menu: what it does, else where it is.
fn entry_key(entry: &Entry, parent: &str, index: usize) -> String {
    match &entry.action {
        Some(Action::Copy(url)) => format!("copy {url}"),
        Some(Action::OpenHub) => "hub".into(),
        Some(Action::Open(url)) => format!("open {url}"),
        Some(Action::Wake(name)) => format!("wake {name}"),
        Some(Action::Direct(_)) => "direct".into(),
        Some(Action::Login(_)) => "login".into(),
        Some(Action::Quit) => "quit".into(),
        None => format!("{parent}/{index}"),
    }
}

/// Gives every entry its id (0 is the root).
fn number(entries: &mut [Entry], parent: &str, ids: &mut MenuIds) {
    for (index, entry) in entries.iter_mut().enumerate() {
        let key = entry_key(entry, parent, index);
        entry.id = ids.id(key.clone());
        number(&mut entry.children, &key, ids);
    }
}

fn find(entries: &[Entry], id: i32) -> Option<&Entry> {
    entries.iter().find_map(|e| {
        if e.id == id {
            Some(e)
        } else {
            find(&e.children, id)
        }
    })
}

fn all_entries<'a>(entries: &'a [Entry], out: &mut Vec<&'a Entry>) {
    for entry in entries {
        out.push(entry);
        all_entries(&entry.children, out);
    }
}

// ---------------------------------------------------------------------------------------
// dbusmenu encoding

/// The dbusmenu properties of `entry` that differ from the defaults, limited to `names` when
/// that is not empty.
fn entry_properties(entry: &Entry, names: &[String]) -> Vec<(&'static str, Value)> {
    let mut props: Vec<(&'static str, Value)> = Vec::new();
    if entry.separator {
        props.push(("type", Value::str("separator")));
    } else {
        props.push(("label", Value::str(&entry.label.replace('_', "__"))));
        if !entry.enabled {
            props.push(("enabled", Value::Bool(false)));
        }
        if let Some(on) = entry.toggle {
            props.push(("toggle-type", Value::str("checkmark")));
            props.push(("toggle-state", Value::I32(i32::from(on))));
        }
        if !entry.children.is_empty() {
            props.push(("children-display", Value::str("submenu")));
        }
    }
    props.retain(|(k, _)| names.is_empty() || names.iter().any(|n| n == k));
    props
}

fn root_properties(names: &[String]) -> Vec<(&'static str, Value)> {
    let mut props = vec![("children-display", Value::str("submenu"))];
    props.retain(|(k, _)| names.is_empty() || names.iter().any(|n| n == k));
    props
}

/// One `(ia{sv}av)` layout node with children down to `depth` levels (-1: all).
fn layout_node(
    id: i32,
    props: Vec<(&'static str, Value)>,
    children: &[Entry],
    depth: i32,
    names: &[String],
) -> Value {
    let kids = if depth == 0 {
        Vec::new()
    } else {
        children
            .iter()
            .map(|c| {
                Value::variant(layout_node(
                    c.id,
                    entry_properties(c, names),
                    &c.children,
                    depth - 1,
                    names,
                ))
            })
            .collect()
    };
    Value::Struct(vec![
        Value::I32(id),
        Value::dict(props),
        Value::Array("v".into(), kids),
    ])
}

/// The layout under `parent`, or `None` when there is no such entry.
fn layout(menu: &[Entry], parent: i32, depth: i32, names: &[String]) -> Option<Value> {
    if parent == 0 {
        return Some(layout_node(0, root_properties(names), menu, depth, names));
    }
    let entry = find(menu, parent)?;
    Some(layout_node(
        entry.id,
        entry_properties(entry, names),
        &entry.children,
        depth,
        names,
    ))
}

/// `a(ia{sv})` for `ids` (every entry when empty); unknown ids are left out.
fn group_properties(menu: &[Entry], ids: &[i32], names: &[String]) -> Value {
    let mut rows = Vec::new();
    let mut every = Vec::new();
    all_entries(menu, &mut every);
    if ids.is_empty() || ids.contains(&0) {
        rows.push(Value::Struct(vec![
            Value::I32(0),
            Value::dict(root_properties(names)),
        ]));
    }
    for entry in every {
        if ids.is_empty() || ids.contains(&entry.id) {
            rows.push(Value::Struct(vec![
                Value::I32(entry.id),
                Value::dict(entry_properties(entry, names)),
            ]));
        }
    }
    Value::Array("(ia{sv})".into(), rows)
}

// ---------------------------------------------------------------------------------------
// The item

fn pixmaps(badge: bool) -> Value {
    let rows = ICON_SIZES
        .iter()
        .map(|&size| {
            Value::Struct(vec![
                Value::I32(size as i32),
                Value::I32(size as i32),
                Value::bytes(&polter_brand::icon::mark_argb(size, badge)),
            ])
        })
        .collect();
    Value::Array("(iiay)".into(), rows)
}

fn no_pixmaps() -> Value {
    Value::Array("(iiay)".into(), Vec::new())
}

struct Tray {
    host: Arc<Host>,
    bus: Bus,
    name: String,
    events: Sender<Event>,
    lang: &'static str,
    plain_icon: Value,
    viewed_icon: Value,
    /// Whether the user service is installed; asked again when the menu opens.
    service: bool,
    snapshot: Snapshot,
    menu: Vec<Entry>,
    ids: MenuIds,
    revision: u32,
}

impl Tray {
    fn new(host: Arc<Host>, bus: Bus, name: String, events: Sender<Event>) -> Tray {
        let lang = system_language();
        let snapshot = Snapshot::default();
        let mut ids = MenuIds::default();
        let mut menu = build_menu(&snapshot, lang);
        number(&mut menu, "", &mut ids);
        Tray {
            host,
            bus,
            name,
            events,
            lang,
            plain_icon: pixmaps(false),
            viewed_icon: pixmaps(true),
            service: crate::linux::service_installed(),
            snapshot,
            menu,
            ids,
            revision: 1,
        }
    }

    /// Registers with the watcher, from another thread: the watcher may call back before it
    /// answers.
    fn register(&self) {
        let bus = self.bus.clone();
        let name = self.name.clone();
        let _ = std::thread::Builder::new()
            .name("tray-register".into())
            .spawn(move || {
                let call = Message::call(
                    WATCHER,
                    WATCHER_PATH,
                    WATCHER,
                    "RegisterStatusNotifierItem",
                    vec![Value::str(&name)],
                );
                if let Err(e) = bus.call(call, Duration::from_secs(10)) {
                    eprintln!("Tray icon: the tray did not take it ({e}).");
                }
            });
    }

    /// Reads the host's state and tells the tray what changed.
    fn refresh(&mut self) {
        let status = local_call(&self.host, "GET", "/api/status", None).unwrap_or_default();
        let login = self.service.then(crate::system::starts_at_login);
        let next = Snapshot::from_status(&status, peers(&self.host), login);
        if next == self.snapshot {
            return;
        }
        let was_viewed = self.snapshot.viewed();
        let old_tip = self.snapshot.headline(self.lang);
        self.snapshot = next;
        let mut menu = build_menu(&self.snapshot, self.lang);
        number(&mut menu, "", &mut self.ids);
        if menu != self.menu {
            self.menu = menu;
            self.revision += 1;
            self.emit_menu(
                "LayoutUpdated",
                vec![Value::U32(self.revision), Value::I32(0)],
            );
        }
        if was_viewed != self.snapshot.viewed() {
            self.emit_item("NewIcon", vec![]);
            self.emit_item("NewAttentionIcon", vec![]);
            self.emit_item("NewStatus", vec![Value::str(self.status())]);
        }
        if old_tip != self.snapshot.headline(self.lang) {
            self.emit_item("NewToolTip", vec![]);
        }
    }

    fn emit_item(&self, member: &str, body: Vec<Value>) {
        let _ = self.bus.emit(ITEM_PATH, ITEM_IFACE, member, body);
    }

    fn emit_menu(&self, member: &str, body: Vec<Value>) {
        let _ = self.bus.emit(MENU_PATH, MENU_IFACE, member, body);
    }

    fn status(&self) -> &'static str {
        if self.snapshot.viewed() {
            "NeedsAttention"
        } else {
            "Active"
        }
    }

    fn icon(&self) -> &Value {
        if self.snapshot.viewed() {
            &self.viewed_icon
        } else {
            &self.plain_icon
        }
    }

    /// The item's properties, by name.
    fn item_property(&self, name: &str) -> Option<Value> {
        let viewed = self.snapshot.viewed();
        // While viewed the themed icon is not used, so that the badged pixmap shows.
        let icon_name = if viewed { "" } else { polter_brand::CLI_NAME };
        Some(match name {
            "Category" => Value::str("ApplicationStatus"),
            "Id" => Value::str(polter_brand::CLI_NAME),
            "Title" => Value::str(APP_NAME),
            "Status" => Value::str(self.status()),
            "WindowId" => Value::I32(0),
            "IconThemePath" => Value::str(""),
            "IconName" => Value::str(icon_name),
            "IconPixmap" => self.icon().clone(),
            "OverlayIconName" => Value::str(""),
            "OverlayIconPixmap" => no_pixmaps(),
            "AttentionIconName" => Value::str(""),
            // Some trays show an attention icon whatever the status, so there is one only
            // while it is due.
            "AttentionIconPixmap" if viewed => self.viewed_icon.clone(),
            "AttentionIconPixmap" => no_pixmaps(),
            "AttentionMovieName" => Value::str(""),
            "ToolTip" => Value::Struct(vec![
                Value::str(icon_name),
                if viewed {
                    self.viewed_icon.clone()
                } else {
                    no_pixmaps()
                },
                Value::str(APP_NAME),
                Value::str(&self.snapshot.headline(self.lang)),
            ]),
            "ItemIsMenu" => Value::Bool(false),
            "Menu" => Value::path(MENU_PATH),
            _ => return None,
        })
    }

    fn menu_property(&self, name: &str) -> Option<Value> {
        Some(match name {
            "Version" => Value::U32(3),
            "TextDirection" => Value::str("ltr"),
            "Status" => Value::str("normal"),
            "IconThemePath" => Value::strings(Vec::<String>::new()),
            _ => return None,
        })
    }

    fn property(&self, iface: &str, name: &str) -> Option<Value> {
        match iface {
            ITEM_IFACE => self.item_property(name),
            MENU_IFACE => self.menu_property(name),
            _ => None,
        }
    }

    fn property_names(iface: &str) -> &'static [&'static str] {
        match iface {
            ITEM_IFACE => &[
                "Category",
                "Id",
                "Title",
                "Status",
                "WindowId",
                "IconThemePath",
                "IconName",
                "IconPixmap",
                "OverlayIconName",
                "OverlayIconPixmap",
                "AttentionIconName",
                "AttentionIconPixmap",
                "AttentionMovieName",
                "ToolTip",
                "ItemIsMenu",
                "Menu",
            ],
            MENU_IFACE => &["Version", "TextDirection", "Status", "IconThemePath"],
            _ => &[],
        }
    }

    /// Answers one method call.
    fn answer(&mut self, call: &Message) {
        let path = call.path.as_deref().unwrap_or("");
        let iface = call.interface.as_deref().unwrap_or("");
        let member = call.member.as_deref().unwrap_or("");
        let result = match (path, iface, member) {
            (_, "org.freedesktop.DBus.Peer", "Ping") => Ok(vec![]),
            (_, "org.freedesktop.DBus.Peer", "GetMachineId") => Ok(vec![Value::str(
                std::fs::read_to_string("/etc/machine-id")
                    .unwrap_or_default()
                    .trim(),
            )]),
            (_, "org.freedesktop.DBus.Introspectable", "Introspect") => match introspection(path) {
                Some(xml) => Ok(vec![Value::str(&xml)]),
                None => Err((
                    "org.freedesktop.DBus.Error.UnknownObject",
                    "No such object.",
                )),
            },
            (ITEM_PATH | MENU_PATH, PROPERTIES_IFACE, _) => self.answer_properties(path, call),
            (ITEM_PATH, ITEM_IFACE | "", _) => self.answer_item(member),
            (MENU_PATH, MENU_IFACE | "", _) => self.answer_menu(member, call),
            _ => Err((
                "org.freedesktop.DBus.Error.UnknownMethod",
                "No such method.",
            )),
        };
        if call.flags & NO_REPLY_EXPECTED != 0 {
            return;
        }
        let _ = match result {
            Ok(body) => self.bus.reply(call, body, Vec::new()),
            Err((name, text)) => self.bus.reply_error(call, name, text),
        };
    }

    fn answer_properties(&self, path: &str, call: &Message) -> Reply {
        let own = if path == ITEM_PATH {
            ITEM_IFACE
        } else {
            MENU_IFACE
        };
        let iface = call.arg(0).and_then(Value::as_str).unwrap_or("");
        let iface = if iface.is_empty() { own } else { iface };
        let unknown = (
            "org.freedesktop.DBus.Error.UnknownProperty",
            "No such property.",
        );
        match call.member.as_deref() {
            Some("Get") if iface == own => {
                let name = call.arg(1).and_then(Value::as_str).unwrap_or("");
                let value = self.property(iface, name).ok_or(unknown)?;
                Ok(vec![Value::variant(value)])
            }
            Some("GetAll") if iface == own => {
                let all = Self::property_names(iface)
                    .iter()
                    .filter_map(|n| self.property(iface, n).map(|v| (*n, v)));
                Ok(vec![Value::dict(all)])
            }
            Some("GetAll") => Ok(vec![Value::dict(Vec::<(&str, Value)>::new())]),
            Some("Set") => Err((
                "org.freedesktop.DBus.Error.PropertyReadOnly",
                "The properties are read-only.",
            )),
            Some("Get") => Err(unknown),
            _ => Err((
                "org.freedesktop.DBus.Error.UnknownMethod",
                "No such method.",
            )),
        }
    }

    fn answer_item(&mut self, member: &str) -> Reply {
        match member {
            "Activate" | "SecondaryActivate" => {
                self.run(Action::OpenHub);
                Ok(vec![])
            }
            // The host draws the menu itself from `Menu`; there is nothing to pop up here.
            "ContextMenu" | "Scroll" => Ok(vec![]),
            _ => Err((
                "org.freedesktop.DBus.Error.UnknownMethod",
                "No such method.",
            )),
        }
    }

    fn answer_menu(&mut self, member: &str, call: &Message) -> Reply {
        let bad = (
            "org.freedesktop.DBus.Error.InvalidArgs",
            "No such menu item.",
        );
        let int = |i: usize| call.arg(i).and_then(Value::as_i32);
        let names = |i: usize| call.arg(i).map(Value::string_list).unwrap_or_default();
        let ids = |i: usize| -> Vec<i32> {
            call.arg(i)
                .and_then(Value::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_i32)
                .collect()
        };
        match member {
            "GetLayout" => {
                let node = layout(
                    &self.menu,
                    int(0).unwrap_or(0),
                    int(1).unwrap_or(-1),
                    &names(2),
                )
                .ok_or(bad)?;
                Ok(vec![Value::U32(self.revision), node])
            }
            "GetGroupProperties" => Ok(vec![group_properties(&self.menu, &ids(0), &names(1))]),
            "GetProperty" => {
                let id = int(0).unwrap_or(-1);
                let name = call.arg(1).and_then(Value::as_str).unwrap_or("");
                let props = if id == 0 {
                    root_properties(&[])
                } else {
                    entry_properties(find(&self.menu, id).ok_or(bad)?, &[])
                };
                let (_, value) = props.into_iter().find(|(k, _)| *k == name).ok_or(bad)?;
                Ok(vec![Value::variant(value)])
            }
            "Event" => {
                let id = int(0).unwrap_or(-1);
                let kind = call.arg(1).and_then(Value::as_str).unwrap_or("");
                if id != 0 && find(&self.menu, id).is_none() {
                    return Err(bad);
                }
                self.menu_event(id, kind);
                Ok(vec![])
            }
            "EventGroup" => {
                let mut missing = Vec::new();
                for event in call.arg(0).and_then(Value::as_array).unwrap_or_default() {
                    let fields = event.as_struct().unwrap_or_default();
                    let id = fields.first().and_then(Value::as_i32).unwrap_or(-1);
                    let kind = fields.get(1).and_then(Value::as_str).unwrap_or("");
                    if id == 0 || find(&self.menu, id).is_some() {
                        self.menu_event(id, kind);
                    } else {
                        missing.push(Value::I32(id));
                    }
                }
                Ok(vec![Value::Array("i".into(), missing)])
            }
            "AboutToShow" => {
                self.about_to_show(&[int(0).unwrap_or(0)]);
                Ok(vec![Value::Bool(false)])
            }
            "AboutToShowGroup" => {
                let ids = ids(0);
                self.about_to_show(&ids);
                let missing = ids
                    .iter()
                    .filter(|&&id| id != 0 && find(&self.menu, id).is_none())
                    .map(|&id| Value::I32(id))
                    .collect();
                Ok(vec![
                    Value::Array("i".into(), Vec::new()),
                    Value::Array("i".into(), missing),
                ])
            }
            _ => Err((
                "org.freedesktop.DBus.Error.UnknownMethod",
                "No such method.",
            )),
        }
    }

    /// The menu is opening: check the user service again and read the state soon.
    fn about_to_show(&mut self, ids: &[i32]) {
        if ids.contains(&0) {
            self.service = crate::linux::service_installed();
            let _ = self.events.send(Event::Refresh);
        }
    }

    fn menu_event(&mut self, id: i32, kind: &str) {
        if kind != "clicked" {
            if kind == "opened" && id == 0 {
                let _ = self.events.send(Event::Refresh);
            }
            return;
        }
        if let Some(action) = find(&self.menu, id).and_then(|e| e.action.clone()) {
            self.run(action);
        }
    }

    /// Does what an entry asks, away from the bus thread, then reads the state again.
    fn run(&self, action: Action) {
        let host = self.host.clone();
        let events = self.events.clone();
        let _ = std::thread::Builder::new()
            .name("tray-action".into())
            .spawn(move || {
                if let Err(e) = perform(&host, &action) {
                    eprintln!("Tray icon: {e}");
                }
                let _ = events.send(Event::Refresh);
            });
    }
}

type Reply = Result<Vec<Value>, (&'static str, &'static str)>;

fn perform(host: &Host, action: &Action) -> Result<(), String> {
    match action {
        Action::Copy(url) => {
            let body = polter_json::object! { "text" => url.as_str() };
            local_call(host, "POST", "/api/clipboard", Some(body)).map(|_| ())
        }
        Action::OpenHub => open_url(&hub_url()),
        Action::Open(url) => open_url(url),
        Action::Wake(name) => {
            let body = polter_json::object! { "peer" => name.as_str() };
            local_call(host, "POST", "/api/wake", Some(body)).map(|_| ())
        }
        Action::Direct(on) => host
            .change_gate(Some(*on), None, false)
            .map(|_| ())
            .map_err(|e| format!("Direct Network: {}", e.message)),
        Action::Login(on) => crate::system::set_starts_at_login(*on),
        Action::Quit => {
            // The host's own stop path waits for this signal and cleans up.
            // SAFETY: kill and getpid have no memory preconditions.
            unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
            Ok(())
        }
    }
}

fn hub_url() -> String {
    format!(
        "http://127.0.0.1:{}{}",
        tailnet::LOOPBACK_PORT,
        crate::web::HUB_PATH
    )
}

/// Opens `url` in the user's browser with `xdg-open`.
fn open_url(url: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("xdg-open could not be run: {e}"))?;
    let _ = child.wait();
    Ok(())
}

/// Calls one of the host's API endpoints as this computer would, without HTTP.
fn local_call(
    host: &Host,
    method: &str,
    path: &str,
    body: Option<Object>,
) -> Result<Object, String> {
    let body = body
        .map(|b| polter_json::to_vec(&polter_json::Value::Object(b)).unwrap_or_default())
        .unwrap_or_default();
    let response = host.handle(ApiCall {
        method: method.into(),
        path: path.into(),
        body,
        local: true,
        ..ApiCall::default()
    });
    let answer = polter_json::parse_object(&response.body).unwrap_or_default();
    if response.status >= 400 {
        return Err(answer.str("error").unwrap_or("request failed").to_string());
    }
    Ok(answer)
}

/// The tailnet's computers with a link, as `/api/peers` lists them, sorted by name.
fn peers(host: &Host) -> Vec<Peer> {
    let mut peers: Vec<Peer> = host
        .access()
        .map(|access| access.peers)
        .unwrap_or_default()
        .iter()
        .filter_map(|node| {
            let url = node.url()?;
            let name = node.node_fqdn.trim_matches('.').split('.').next()?;
            Some(Peer {
                name: name.to_string(),
                url,
                online: node.online,
                controlling: host.media().is_driven_by(&node.id),
            })
        })
        .collect();
    peers.sort_by(|a, b| polter_json::compare_keys(&a.name, &b.name));
    peers
}

fn introspection(path: &str) -> Option<String> {
    let common = r#"<interface name="org.freedesktop.DBus.Introspectable"><method name="Introspect"><arg name="xml" type="s" direction="out"/></method></interface>
<interface name="org.freedesktop.DBus.Peer"><method name="Ping"/><method name="GetMachineId"><arg name="id" type="s" direction="out"/></method></interface>
<interface name="org.freedesktop.DBus.Properties"><method name="Get"><arg name="interface" type="s" direction="in"/><arg name="name" type="s" direction="in"/><arg name="value" type="v" direction="out"/></method><method name="GetAll"><arg name="interface" type="s" direction="in"/><arg name="values" type="a{sv}" direction="out"/></method><method name="Set"><arg name="interface" type="s" direction="in"/><arg name="name" type="s" direction="in"/><arg name="value" type="v" direction="in"/></method><signal name="PropertiesChanged"><arg type="s"/><arg type="a{sv}"/><arg type="as"/></signal></interface>
"#;
    let body = match path {
        "/" => r#"<node name="StatusNotifierItem"/><node name="MenuBar"/>"#.to_string(),
        ITEM_PATH => format!("{common}{ITEM_XML}"),
        MENU_PATH => format!("{common}{MENU_XML}"),
        _ => return None,
    };
    Some(format!(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \
         \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n{body}\n</node>\n"
    ))
}

const ITEM_XML: &str = r#"<interface name="org.kde.StatusNotifierItem">
<property name="Category" type="s" access="read"/>
<property name="Id" type="s" access="read"/>
<property name="Title" type="s" access="read"/>
<property name="Status" type="s" access="read"/>
<property name="WindowId" type="i" access="read"/>
<property name="IconThemePath" type="s" access="read"/>
<property name="IconName" type="s" access="read"/>
<property name="IconPixmap" type="a(iiay)" access="read"/>
<property name="OverlayIconName" type="s" access="read"/>
<property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
<property name="AttentionIconName" type="s" access="read"/>
<property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
<property name="AttentionMovieName" type="s" access="read"/>
<property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
<property name="ItemIsMenu" type="b" access="read"/>
<property name="Menu" type="o" access="read"/>
<method name="ContextMenu"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
<method name="Activate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
<method name="SecondaryActivate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
<method name="Scroll"><arg name="delta" type="i" direction="in"/><arg name="orientation" type="s" direction="in"/></method>
<signal name="NewTitle"/>
<signal name="NewIcon"/>
<signal name="NewAttentionIcon"/>
<signal name="NewOverlayIcon"/>
<signal name="NewToolTip"/>
<signal name="NewStatus"><arg name="status" type="s"/></signal>
</interface>"#;

const MENU_XML: &str = r#"<interface name="com.canonical.dbusmenu">
<property name="Version" type="u" access="read"/>
<property name="TextDirection" type="s" access="read"/>
<property name="Status" type="s" access="read"/>
<property name="IconThemePath" type="as" access="read"/>
<method name="GetLayout"><arg name="parentId" type="i" direction="in"/><arg name="recursionDepth" type="i" direction="in"/><arg name="propertyNames" type="as" direction="in"/><arg name="revision" type="u" direction="out"/><arg name="layout" type="(ia{sv}av)" direction="out"/></method>
<method name="GetGroupProperties"><arg name="ids" type="ai" direction="in"/><arg name="propertyNames" type="as" direction="in"/><arg name="properties" type="a(ia{sv})" direction="out"/></method>
<method name="GetProperty"><arg name="id" type="i" direction="in"/><arg name="name" type="s" direction="in"/><arg name="value" type="v" direction="out"/></method>
<method name="Event"><arg name="id" type="i" direction="in"/><arg name="eventId" type="s" direction="in"/><arg name="data" type="v" direction="in"/><arg name="timestamp" type="u" direction="in"/></method>
<method name="EventGroup"><arg name="events" type="a(isvu)" direction="in"/><arg name="idErrors" type="ai" direction="out"/></method>
<method name="AboutToShow"><arg name="id" type="i" direction="in"/><arg name="needUpdate" type="b" direction="out"/></method>
<method name="AboutToShowGroup"><arg name="ids" type="ai" direction="in"/><arg name="updatesNeeded" type="ai" direction="out"/><arg name="idErrors" type="ai" direction="out"/></method>
<signal name="ItemsPropertiesUpdated"><arg name="updatedProps" type="a(ia{sv})"/><arg name="removedProps" type="a(ias)"/></signal>
<signal name="LayoutUpdated"><arg name="revision" type="u"/><arg name="parent" type="i"/></signal>
<signal name="ItemActivationRequested"><arg name="id" type="i"/><arg name="timestamp" type="u"/></signal>
</interface>"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn status(json: &str) -> Object {
        polter_json::parse_object(json.as_bytes()).unwrap()
    }

    fn peer(name: &str, online: bool, controlling: bool) -> Peer {
        Peer {
            name: name.into(),
            url: format!("https://{name}.tail.ts.net:7443"),
            online,
            controlling,
        }
    }

    fn numbered(snap: &Snapshot) -> Vec<Entry> {
        let mut menu = build_menu(snap, "en");
        number(&mut menu, "", &mut MenuIds::default());
        menu
    }

    fn labels(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| {
                if e.separator {
                    "---".to_string()
                } else {
                    e.label.clone()
                }
            })
            .collect()
    }

    #[test]
    fn languages_come_from_the_locale() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(language_of(&v(&["de_DE.UTF-8"])), "de");
        assert_eq!(language_of(&v(&["zh_TW.UTF-8"])), "zh-Hant");
        assert_eq!(language_of(&v(&["zh_CN"])), "zh-Hans");
        assert_eq!(language_of(&v(&["vi:pt_BR", "en_US"])), "pt");
        assert_eq!(language_of(&v(&["C.UTF-8", "POSIX"])), "en");
        assert_eq!(language_of(&[]), "en");
        assert_eq!(text("de", "menu.quit", &[]), "Polter beenden");
        assert_eq!(text("xx", "menu.quit", &[]), "Quit Polter");
        assert_eq!(
            text("fr", "menu.controlling", &[("name", "pc")]),
            "pc · Contrôle cet ordinateur"
        );
        assert_eq!(text("en", "no.such.key", &[]), "no.such.key");
        // Every language has a full table, so a lookup never lands on a neighbouring key.
        let keys = ui_strings::KEY_LIST.split('\n').count();
        for (code, block) in ui_strings::LANGUAGE_TABLES {
            assert_eq!(block.split('\n').count(), keys, "{code}");
        }
    }

    #[test]
    fn status_becomes_a_snapshot() {
        let snap = Snapshot::from_status(
            &status(
                r#"{"url":"https://me.tail.ts.net:7443","connections":1,
                "sessions":[{"direct":true,"width":1920,"height":1080}],
                "direct":{"enabled":true,"listening":true,"port":7444,"addresses":[
                  {"label":"Wi-Fi","address":"192.168.1.5","shareUrl":"http://192.168.1.5:7444/#t"},
                  {"label":"","address":"10.0.0.2","shareUrl":"http://10.0.0.2:7444/#t"}]},
                "wakeablePeers":[{"name":"nas","mac":"aa:bb:cc:dd:ee:ff"}],
                "launchAtLogin":true}"#,
            ),
            vec![],
            Some(true),
        );
        assert!(snap.viewed() && snap.tailnet && snap.direct);
        assert_eq!(snap.links.len(), 3);
        assert_eq!(snap.links[1].label.as_deref(), Some("Wi-Fi"));
        assert_eq!(snap.links[2].label.as_deref(), Some("10.0.0.2"));
        assert_eq!(
            snap.viewers,
            vec![Viewer {
                direct: true,
                size: Some((1920, 1080))
            }]
        );
        assert_eq!(snap.wakeable, ["nas"]);
        // Share links of Direct Network only while it is on.
        let off = Snapshot::from_status(
            &status(
                r#"{"direct":{"enabled":false,"error":"port taken","addresses":[{"shareUrl":"x"}]}}"#,
            ),
            vec![],
            None,
        );
        assert!(off.links.is_empty() && !off.direct && !off.tailnet);
        assert_eq!(off.direct_problem.as_deref(), Some("port taken"));
        assert_eq!(off.headline("en"), "Polter · Local");
    }

    #[test]
    fn menu_follows_the_state() {
        let snap = Snapshot {
            connections: 1,
            tailnet: true,
            links: vec![Link {
                label: None,
                url: "https://me:7443".into(),
            }],
            viewers: vec![Viewer {
                direct: false,
                size: Some((1280, 800)),
            }],
            direct: false,
            peers: vec![
                peer("alpha", true, true),
                peer("beta", true, false),
                peer("gamma", false, false),
                peer("nas", false, false),
            ],
            wakeable: vec!["nas".into(), "far".into()],
            login: Some(true),
            ..Snapshot::default()
        };
        let menu = numbered(&snap);
        assert_eq!(
            labels(&menu),
            [
                "Polter · 1 connected",
                "---",
                "Copy Link",
                "Open Polter…",
                "---",
                "Tailscale · 1280×800",
                "---",
                "My Devices",
                "---",
                "Direct Network",
                "Launch at login",
                "---",
                "Quit Polter",
            ]
        );
        assert!(!menu[0].enabled && menu[2].enabled);
        assert_eq!(menu[2].action, Some(Action::Copy("https://me:7443".into())));
        let devices = &menu[7].children;
        assert_eq!(
            labels(devices),
            [
                "alpha · Controlling this computer",
                "beta",
                "gamma · Unavailable",
                "nas · Wake",
                "far · Wake",
            ]
        );
        assert_eq!(
            devices[1].action,
            Some(Action::Open("https://beta.tail.ts.net:7443".into()))
        );
        assert!(!devices[2].enabled && devices[2].action.is_none());
        assert_eq!(devices[3].action, Some(Action::Wake("nas".into())));
        assert_eq!(menu[9].toggle, Some(false));
        assert_eq!(menu[9].action, Some(Action::Direct(true)));
        assert_eq!(menu[10].action, Some(Action::Login(false)));
        assert_eq!(menu[12].action, Some(Action::Quit));
        // Ids run depth first from 1, children right after their parent.
        assert_eq!(menu[7].id, 8);
        assert_eq!(devices[0].id, 9);
        assert_eq!(menu[8].id, 14);
        assert_eq!(
            find(&menu, 12).map(|e| e.label.as_str()),
            Some("nas · Wake")
        );

        let quiet = numbered(&Snapshot::default());
        assert_eq!(
            labels(&quiet),
            [
                "Polter · Local",
                "---",
                "Connecting to Tailscale…",
                "Open Polter…",
                "---",
                "My Devices",
                "---",
                "Direct Network",
                "---",
                "Quit Polter",
            ]
        );
        assert_eq!(
            labels(&quiet[5].children),
            ["No other Polter desktops online"]
        );
    }

    #[test]
    fn ids_stay_with_their_entries() {
        let mut ids = MenuIds::default();
        let mut before = build_menu(&Snapshot::default(), "en");
        number(&mut before, "", &mut ids);
        let viewed = Snapshot {
            connections: 1,
            viewers: vec![Viewer {
                direct: true,
                size: None,
            }],
            direct: true,
            ..Snapshot::default()
        };
        let mut after = build_menu(&viewed, "en");
        number(&mut after, "", &mut ids);
        let id_of = |menu: &[Entry], action: &Action| {
            menu.iter()
                .find(|e| e.action.as_ref() == Some(action))
                .map(|e| e.id)
        };
        // Rows were added above them, yet Quit, the hub and the toggle keep their ids.
        assert_eq!(id_of(&before, &Action::Quit), id_of(&after, &Action::Quit));
        assert_eq!(
            id_of(&before, &Action::OpenHub),
            id_of(&after, &Action::OpenHub)
        );
        assert_eq!(
            id_of(&before, &Action::Direct(true)),
            id_of(&after, &Action::Direct(false))
        );
        let mut seen = Vec::new();
        let mut every = Vec::new();
        all_entries(&after, &mut every);
        for entry in every {
            assert!(!seen.contains(&entry.id), "id {} twice", entry.id);
            seen.push(entry.id);
        }
    }

    #[test]
    fn several_links_say_where_they_lead() {
        let snap = Snapshot {
            links: vec![
                Link {
                    label: None,
                    url: "a".into(),
                },
                Link {
                    label: Some("Wi-Fi".into()),
                    url: "b".into(),
                },
            ],
            tailnet_problem: Some("Tailscale is not running.\nStart it.".into()),
            ..Snapshot::default()
        };
        let menu = numbered(&snap);
        assert_eq!(
            labels(&menu)[..5],
            [
                "Polter · Local",
                "Tailscale is not running. Start it.",
                "---",
                "Copy Link · Tailscale",
                "Copy Link · Wi-Fi"
            ]
        );
        assert_eq!(row_text(&"x".repeat(200)).chars().count(), ROW_TEXT_LIMIT);
    }

    fn dict_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        v.get(key)
    }

    #[test]
    fn layout_maps_the_menu_to_dbusmenu() {
        let snap = Snapshot {
            peers: vec![peer("beta", true, false)],
            login: Some(false),
            ..Snapshot::default()
        };
        let menu = numbered(&snap);
        let root = layout(&menu, 0, -1, &[]).unwrap();
        assert_eq!(root.signature(), "(ia{sv}av)");
        let fields = root.as_struct().unwrap();
        assert_eq!(fields[0], Value::I32(0));
        assert_eq!(
            dict_get(&fields[1], "children-display").and_then(Value::as_str),
            Some("submenu")
        );
        let kids = fields[2].as_array().unwrap();
        assert_eq!(kids.len(), menu.len());
        let first = kids[0].inner().as_struct().unwrap();
        assert_eq!(first[0], Value::I32(1));
        assert_eq!(
            dict_get(&first[1], "label").and_then(Value::as_str),
            Some("Polter · Local")
        );
        assert_eq!(
            dict_get(&first[1], "enabled").and_then(Value::as_bool),
            Some(false)
        );
        let sep = kids[1].inner().as_struct().unwrap();
        assert_eq!(
            dict_get(&sep[1], "type").and_then(Value::as_str),
            Some("separator")
        );
        assert!(dict_get(&sep[1], "label").is_none());
        // The devices submenu carries its children; a toggle its state.
        let devices = kids[5].inner().as_struct().unwrap();
        assert_eq!(
            dict_get(&devices[1], "children-display").and_then(Value::as_str),
            Some("submenu")
        );
        assert_eq!(devices[2].as_array().unwrap().len(), 1);
        let direct = kids[7].inner().as_struct().unwrap();
        assert_eq!(
            dict_get(&direct[1], "toggle-type").and_then(Value::as_str),
            Some("checkmark")
        );
        assert_eq!(
            dict_get(&direct[1], "toggle-state").and_then(Value::as_i32),
            Some(0)
        );

        // Depth 1 stops below the top level; a parent id gives its own subtree.
        let shallow = layout(&menu, 0, 1, &[]).unwrap();
        let top = shallow.as_struct().unwrap()[2].as_array().unwrap();
        assert!(top[5].inner().as_struct().unwrap()[2]
            .as_array()
            .unwrap()
            .is_empty());
        let sub = layout(&menu, menu[5].id, -1, &["label".to_string()]).unwrap();
        let sub = sub.as_struct().unwrap();
        assert_eq!(sub[0], Value::I32(menu[5].id));
        assert!(dict_get(&sub[1], "children-display").is_none());
        let beta = sub[2].as_array().unwrap()[0].inner().as_struct().unwrap();
        assert_eq!(
            dict_get(&beta[1], "label").and_then(Value::as_str),
            Some("beta")
        );
        assert!(layout(&menu, 999, -1, &[]).is_none());

        // Group properties: chosen ids, or every entry and the root.
        let group = group_properties(&menu, &[1, 999], &[]);
        assert_eq!(group.signature(), "a(ia{sv})");
        assert_eq!(group.as_array().unwrap().len(), 1);
        let all = group_properties(&menu, &[], &["label".to_string()]);
        assert_eq!(all.as_array().unwrap().len(), 1 + menu.len() + 1);

        // The whole reply encodes and decodes.
        let reply = Message::call(
            "a.b",
            MENU_PATH,
            MENU_IFACE,
            "GetLayout",
            vec![Value::U32(2), root],
        );
        let bytes = reply.encode(1).unwrap();
        let (back, _) = polter_portal::dbus::decode(&bytes).unwrap();
        assert_eq!(back.signature(), "u(ia{sv}av)");
    }

    #[test]
    fn labels_keep_their_underscores() {
        let entry = Entry::item("my_pc".into(), Action::OpenHub);
        let props = entry_properties(&entry, &[]);
        assert_eq!(props[0].1, Value::str("my__pc"));
    }

    #[test]
    fn pixmaps_have_every_size() {
        let icons = pixmaps(false);
        assert_eq!(icons.signature(), "a(iiay)");
        let rows = icons.as_array().unwrap();
        assert_eq!(rows.len(), ICON_SIZES.len());
        for (row, size) in rows.iter().zip(ICON_SIZES) {
            let fields = row.as_struct().unwrap();
            assert_eq!(fields[0], Value::I32(size as i32));
            assert_eq!(
                fields[2].as_array().unwrap().len(),
                (size * size * 4) as usize
            );
        }
    }

    #[test]
    fn introspection_names_both_objects() {
        let root = introspection("/").unwrap();
        assert!(root.contains("StatusNotifierItem") && root.contains("MenuBar"));
        assert!(introspection(ITEM_PATH)
            .unwrap()
            .contains(r#"<interface name="org.kde.StatusNotifierItem">"#));
        assert!(introspection(MENU_PATH)
            .unwrap()
            .contains(r#"<method name="GetLayout">"#));
        assert!(introspection("/nothing").is_none());
    }
}
