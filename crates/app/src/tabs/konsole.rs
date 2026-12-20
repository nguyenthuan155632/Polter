//! Konsole's tabs over its own D-Bus interface on the session bus, which works whether or not
//! Qt joined the accessibility bus: the service `org.kde.konsole-<pid>`, a window per
//! `/Windows/<n>` (`sessionList`, `currentSession`, `setCurrentSession`) and a session per
//! `/Sessions/<n>` (`title`). A Konsole with several windows is matched by the title of each
//! window's current session, which its X11 title starts with.

use std::sync::Arc;

use polter_portal::dbus::Value;

use super::atspi::{fit, Call, Connect, Link, LivePeer, Peer, ATSPI_TIMEOUT};
use super::{pick, Tab, TabList, TabRef, TabSource};
use crate::window::WindowInfo;

const WINDOW: &str = "org.kde.konsole.Window";
const SESSION: &str = "org.kde.konsole.Session";
/// `title(role)`: the title the tab shows.
const DISPLAYED_TITLE: i32 = 1;

/// The bus name of Konsole `pid`.
pub fn service(pid: i32) -> String {
    format!("org.kde.konsole-{pid}")
}

/// The numbered child nodes in an introspection answer, in order.
pub fn child_nodes(xml: &str) -> Vec<u32> {
    let mut nodes: Vec<u32> = xml
        .split("<node ")
        .skip(1)
        .filter_map(|rest| {
            let rest = rest.trim_start().strip_prefix("name=")?;
            let quote = rest.chars().next()?;
            let name = rest[1..].split(quote).next()?;
            name.parse().ok()
        })
        .collect();
    nodes.sort_unstable();
    nodes
}

/// One Konsole window: its object number, sessions in tab order and the current one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KonsoleWindow {
    pub number: u32,
    pub sessions: Vec<i32>,
    pub current: Option<i32>,
}

/// The windows of Konsole `pid`.
fn windows(bus: &dyn Peer, pid: i32) -> Option<Vec<KonsoleWindow>> {
    let service = service(pid);
    let xml = bus.call(Call::new(
        &service,
        "/Windows",
        "org.freedesktop.DBus.Introspectable",
        "Introspect",
        vec![],
    ))?;
    let numbers = child_nodes(xml.first()?.as_str()?);
    let mut calls = Vec::new();
    for n in &numbers {
        let path = format!("/Windows/{n}");
        calls.push(Call::new(&service, &path, WINDOW, "sessionList", vec![]));
        calls.push(Call::new(&service, &path, WINDOW, "currentSession", vec![]));
    }
    let mut replies = bus.calls(calls).into_iter();
    let windows = numbers
        .into_iter()
        .filter_map(|number| {
            let (list, current) = (replies.next()?, replies.next()?);
            let sessions: Vec<i32> = list?
                .first()?
                .string_list()
                .iter()
                .filter_map(|s| s.parse().ok())
                .collect();
            let current = current.and_then(|c| c.first()?.as_i32());
            Some(KonsoleWindow {
                number,
                sessions,
                current,
            })
        })
        .filter(|w| !w.sessions.is_empty())
        .collect();
    Some(windows)
}

/// The shown title of each session.
fn titles(bus: &dyn Peer, pid: i32, sessions: &[i32]) -> Vec<Option<String>> {
    let service = service(pid);
    let calls = sessions
        .iter()
        .map(|s| {
            let path = format!("/Sessions/{s}");
            Call::new(
                &service,
                &path,
                SESSION,
                "title",
                vec![Value::I32(DISPLAYED_TITLE)],
            )
        })
        .collect();
    bus.calls(calls)
        .into_iter()
        .map(|r| Some(r?.first()?.as_str()?.to_string()))
        .collect()
}

/// The Konsole window that is `window` with its tabs: the only one, or the one whose current
/// session's title fits the window's title best (a tie is no answer).
fn read(bus: &dyn Peer, window: &WindowInfo) -> Option<(KonsoleWindow, TabList)> {
    let all = windows(bus, window.pid)?;
    let mut read: Vec<(KonsoleWindow, TabList)> = all
        .into_iter()
        .map(|w| {
            let names = titles(bus, window.pid, &w.sessions);
            let tabs = w
                .sessions
                .iter()
                .zip(names)
                .enumerate()
                .map(|(at, (session, title))| Tab {
                    id: at.to_string(),
                    title: title.unwrap_or_default(),
                    selected: w.current == Some(*session),
                })
                .collect();
            (w, TabList { tabs })
        })
        .collect();
    if read.len() <= 1 {
        return read.pop();
    }
    let score = |list: &TabList| {
        list.tabs
            .iter()
            .find(|t| t.selected)
            .map_or(0, |t| fit(&t.title, &window.title))
    };
    let best = read
        .iter()
        .map(|(_, l)| score(l))
        .max()
        .filter(|b| *b > 0)?;
    let mut alike: Vec<_> = read.into_iter().filter(|(_, l)| score(l) == best).collect();
    (alike.len() == 1).then(|| alike.pop()).flatten()
}

/// Konsole's tabs over the session bus.
pub struct KonsoleTabs {
    link: Link,
}

impl Default for KonsoleTabs {
    fn default() -> Self {
        Self::new()
    }
}

impl KonsoleTabs {
    /// Over this session's bus.
    pub fn new() -> KonsoleTabs {
        KonsoleTabs::over(Box::new(|| {
            Some(Arc::new(LivePeer::session(ATSPI_TIMEOUT)?) as Arc<dyn Peer>)
        }))
    }

    /// Over the bus `connect` gives.
    pub fn over(connect: Connect) -> KonsoleTabs {
        KonsoleTabs {
            link: Link::new(connect),
        }
    }
}

impl TabSource for KonsoleTabs {
    fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
        let bus = self.link.get()?;
        read(bus.as_ref(), window).map(|(_, list)| list)
    }

    fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
        let Some(bus) = self.link.get() else {
            return false;
        };
        let Some((konsole, list)) = read(bus.as_ref(), window) else {
            return false;
        };
        let Some(session) = pick(&list, tab).and_then(|at| konsole.sessions.get(at)) else {
            return false;
        };
        let path = format!("/Windows/{}", konsole.number);
        bus.call(Call::new(
            &service(window.pid),
            &path,
            WINDOW,
            "setCurrentSession",
            vec![Value::I32(*session)],
        ))
        .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::super::atspi::tests::FakeBus;
    use super::*;
    use crate::window::Rect;

    /// `/Windows` of Konsole 21.12 with two windows, as `Introspect` answers it.
    const WINDOWS: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect">
      <arg name="xml_data" type="s" direction="out"/>
    </method>
  </interface>
  <node name="2"/>
  <node name="1"/>
</node>
"#;

    const K: &str = "org.kde.konsole-84";

    fn konsole(windows: &str) -> FakeBus {
        let fake = FakeBus::default();
        let introspect = vec![Value::str(windows)];
        fake.on(K, "/Windows", "Introspect", vec![], introspect);
        let window = |n: u32, sessions: &[&str], current: i32| {
            let path = format!("/Windows/{n}");
            fake.on(
                K,
                &path,
                "sessionList",
                vec![],
                vec![Value::strings(sessions)],
            );
            fake.on(
                K,
                &path,
                "currentSession",
                vec![],
                vec![Value::I32(current)],
            );
        };
        window(1, &["1", "3", "4"], 3);
        window(2, &["2"], 2);
        for (session, title) in [
            (1, "src : bash"),
            (2, "logs : tail"),
            (3, "~ : vim"),
            (4, "~ : htop"),
        ] {
            let path = format!("/Sessions/{session}");
            let role = vec![Value::I32(DISPLAYED_TITLE)];
            fake.on(K, &path, "title", role, vec![Value::str(title)]);
        }
        fake
    }

    fn window(title: &str) -> WindowInfo {
        WindowInfo {
            id: 7,
            pid: 84,
            app: "Konsole".into(),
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

    fn source(fake: Arc<FakeBus>) -> KonsoleTabs {
        KonsoleTabs::over(Box::new(move || Some(fake.clone() as Arc<dyn Peer>)))
    }

    fn titles(list: &TabList) -> Vec<(&str, &str, bool)> {
        list.tabs
            .iter()
            .map(|t| (t.id.as_str(), t.title.as_str(), t.selected))
            .collect()
    }

    #[test]
    fn windows_are_numbered_nodes() {
        assert_eq!(child_nodes(WINDOWS), vec![1, 2]);
        assert_eq!(child_nodes("<node name='5'/><node name=\"x\"/>"), vec![5]);
        assert!(child_nodes("").is_empty());
    }

    #[test]
    fn the_window_is_matched_by_its_current_session() {
        let tabs = source(Arc::new(konsole(WINDOWS)));
        let list = tabs.tabs(&window("~ : vim — Konsole")).unwrap();
        assert_eq!(
            titles(&list),
            vec![
                ("0", "src : bash", false),
                ("1", "~ : vim", true),
                ("2", "~ : htop", false)
            ]
        );
        let list = tabs.tabs(&window("logs : tail — Konsole")).unwrap();
        assert_eq!(titles(&list), vec![("0", "logs : tail", true)]);
        // A title that fits no window, or Konsole not on the bus.
        assert!(tabs.tabs(&window("something else")).is_none());
        let other = WindowInfo {
            pid: 85,
            ..window("~ : vim — Konsole")
        };
        assert!(tabs.tabs(&other).is_none());
    }

    #[test]
    fn a_single_window_needs_no_title() {
        let tabs = source(Arc::new(konsole("<node><node name=\"1\"/></node>")));
        let list = tabs.tabs(&window("renamed")).unwrap();
        assert_eq!(list.tabs.len(), 3);
    }

    #[test]
    fn a_switch_sets_the_current_session() {
        let fake = Arc::new(konsole(WINDOWS));
        let set = vec![Value::I32(4)];
        fake.on(K, "/Windows/1", "setCurrentSession", set, vec![]);
        let tabs = source(fake.clone());
        let htop = TabRef {
            id: "2".into(),
            title: Some("~ : htop".into()),
        };
        assert!(tabs.select(&window("~ : vim — Konsole"), &htop));
        assert!(fake
            .called("/Windows/1")
            .contains(&"setCurrentSession".to_string()));
        // No such tab.
        let missing = TabRef {
            id: "9".into(),
            title: None,
        };
        assert!(!tabs.select(&window("~ : vim — Konsole"), &missing));
    }
}
