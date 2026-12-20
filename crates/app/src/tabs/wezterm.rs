//! WezTerm's tabs over its command line (`wezterm cli list`, `wezterm cli activate-tab`),
//! asking the GUI process that owns the window over its own socket
//! (`$XDG_RUNTIME_DIR/wezterm/gui-sock-<pid>`).
//!
//! The list has no X11 window ids and does not say which tab of a window is shown, so both come
//! from the window title as WezTerm writes it by default: `[Z] ` when zoomed, `[<tab>/<tabs>] `
//! when there are several tabs, then the title of the shown tab's active pane. A window whose
//! title does not read that way (a custom `format-window-title`), or that fits more than one
//! WezTerm window, shows no tabs.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use polter_json::Value;

use super::kitty::run_command;
use super::{pick, Tab, TabList, TabRef, TabSource};
use crate::window::WindowInfo;

/// How long one `wezterm cli` call may take.
pub const WEZTERM_TIMEOUT: Duration = Duration::from_secs(2);

/// One WezTerm window: its tabs in order, each with its id, the title its tab bar shows and
/// the title of its active pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WezWindow {
    pub id: i64,
    pub tabs: Vec<WezTab>,
}

/// One tab of a [`WezWindow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WezTab {
    pub id: i64,
    pub title: String,
    pub pane_title: String,
}

/// The windows in a `wezterm cli list --format json` answer: one entry per pane, in window and
/// tab order.
pub fn parse_list(answer: &[u8]) -> Option<Vec<WezWindow>> {
    let Ok(Value::Array(panes)) = polter_json::parse(answer) else {
        return None;
    };
    let mut windows: Vec<WezWindow> = Vec::new();
    for pane in panes.iter().filter_map(Value::as_object) {
        let (Some(window), Some(tab)) = (pane.int("window_id"), pane.int("tab_id")) else {
            continue;
        };
        let title = pane.str("title").unwrap_or_default().to_string();
        let active = pane.bool("is_active").unwrap_or(true);
        let at = match windows.iter().position(|w| w.id == window) {
            Some(at) => at,
            None => {
                windows.push(WezWindow {
                    id: window,
                    tabs: Vec::new(),
                });
                windows.len() - 1
            }
        };
        let named = pane.str("tab_title").unwrap_or_default().trim();
        let shown = match named.is_empty() {
            true => title.clone(),
            false => named.to_string(),
        };
        let tabs = &mut windows[at].tabs;
        match tabs.iter_mut().find(|t| t.id == tab) {
            Some(known) if active => {
                known.title = shown;
                known.pane_title = title;
            }
            Some(_) => {}
            None => tabs.push(WezTab {
                id: tab,
                title: shown,
                pane_title: title,
            }),
        }
    }
    Some(windows)
}

/// A window title as WezTerm writes it by default: the shown tab and the number of tabs (`None`
/// without the `[<tab>/<tabs>] ` part), and the active pane's title.
pub fn read_title(title: &str) -> (Option<(usize, usize)>, &str) {
    let title = title.strip_prefix("[Z] ").unwrap_or(title);
    let counted = title.strip_prefix('[').and_then(|rest| {
        let (count, rest) = rest.split_once("] ")?;
        let (at, of) = count.split_once('/')?;
        Some(((at.parse().ok()?, of.parse().ok()?), rest))
    });
    match counted {
        Some((count, rest)) => (Some(count), rest),
        None => (None, title),
    }
}

/// The tabs of the one WezTerm window whose title is `title`, with the shown one selected.
pub fn tabs_of(windows: &[WezWindow], title: &str) -> Option<TabList> {
    let (count, pane) = read_title(title);
    let (at, of) = count.unwrap_or((1, 1));
    let mut fits = windows.iter().filter(|w| {
        w.tabs.len() == of && at >= 1 && w.tabs.get(at - 1).is_some_and(|t| t.pane_title == pane)
    });
    let (Some(window), None) = (fits.next(), fits.next()) else {
        return None;
    };
    Some(TabList {
        tabs: window
            .tabs
            .iter()
            .enumerate()
            .map(|(place, tab)| Tab {
                id: tab.id.to_string(),
                title: tab.title.clone(),
                selected: place + 1 == at,
            })
            .collect(),
    })
}

/// The socket of the WezTerm GUI process `pid`.
fn socket(pid: i32) -> Option<PathBuf> {
    let name = format!("gui-sock-{pid}");
    let mut places = Vec::new();
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        places.push(PathBuf::from(dir).join("wezterm"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|d| !d.is_empty()) {
        places.push(PathBuf::from(home).join(".local/share/wezterm"));
    }
    places
        .into_iter()
        .map(|p| p.join(&name))
        .find(|p| p.exists())
}

/// `wezterm cli --no-auto-start <args>` against the GUI process owning `window` (which never
/// starts a mux server of its own).
fn ask(window: &WindowInfo, args: &[&str]) -> Option<Vec<u8>> {
    let socket = socket(window.pid)?;
    let program = std::fs::read_link(format!("/proc/{}/exe", window.pid))
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("wezterm")))
        .filter(|cli| cli.exists())
        .unwrap_or_else(|| PathBuf::from("wezterm"));
    let mut command = Command::new(program);
    command
        .env("WEZTERM_UNIX_SOCKET", socket)
        .args(["cli", "--no-auto-start"])
        .args(args);
    run_command(command, WEZTERM_TIMEOUT)
}

/// WezTerm's tabs over its command line.
#[derive(Default)]
pub struct WezTermTabs;

impl TabSource for WezTermTabs {
    fn tabs(&self, window: &WindowInfo) -> Option<TabList> {
        let windows = parse_list(&ask(window, &["list", "--format", "json"])?)?;
        tabs_of(&windows, &window.title)
    }

    fn select(&self, window: &WindowInfo, tab: &TabRef) -> bool {
        let Some(list) = self.tabs(window) else {
            return false;
        };
        let Some(at) = pick(&list, tab) else {
            return false;
        };
        let id = list.tabs[at].id.clone();
        ask(window, &["activate-tab", "--tab-id", &id]).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `wezterm cli list --format json` of WezTerm 20240203 (cut short): window 0 with three
    /// tabs, the second split in two panes; window 1 with one tab.
    const LIST: &str = r#"[
  {"window_id": 0, "tab_id": 0, "pane_id": 0, "workspace": "default", "title": "dash",
   "tab_title": "", "window_title": "", "is_active": true, "is_zoomed": false},
  {"window_id": 0, "tab_id": 1, "pane_id": 1, "title": "dev@host: ~", "tab_title": "",
   "window_title": "dev@host: ~", "is_active": false, "is_zoomed": false},
  {"window_id": 0, "tab_id": 1, "pane_id": 3, "title": "vim", "tab_title": "edit",
   "window_title": "dev@host: ~", "is_active": true, "is_zoomed": false},
  {"window_id": 0, "tab_id": 2, "pane_id": 2, "title": "top", "tab_title": "",
   "window_title": "dev@host: ~", "is_active": true, "is_zoomed": false},
  {"window_id": 1, "tab_id": 4, "pane_id": 5, "title": "top", "tab_title": "",
   "window_title": "", "is_active": true, "is_zoomed": false}
]"#;

    fn titles(list: &TabList) -> Vec<(&str, &str, bool)> {
        list.tabs
            .iter()
            .map(|t| (t.id.as_str(), t.title.as_str(), t.selected))
            .collect()
    }

    #[test]
    fn panes_are_grouped_into_windows_and_tabs() {
        let windows = parse_list(LIST.as_bytes()).unwrap();
        assert_eq!(windows.len(), 2);
        let tab = |id, title: &str, pane: &str| WezTab {
            id,
            title: title.into(),
            pane_title: pane.into(),
        };
        assert_eq!(
            windows[0].tabs,
            vec![
                tab(0, "dash", "dash"),
                tab(1, "edit", "vim"),
                tab(2, "top", "top")
            ]
        );
        assert!(parse_list(b"{}").is_none());
    }

    #[test]
    fn titles_are_read_as_wezterm_writes_them() {
        assert_eq!(read_title("[3/3] top"), (Some((3, 3)), "top"));
        assert_eq!(read_title("[Z] [1/2] vim"), (Some((1, 2)), "vim"));
        assert_eq!(read_title("top"), (None, "top"));
        assert_eq!(read_title("[draft] notes"), (None, "[draft] notes"));
    }

    #[test]
    fn the_window_and_its_shown_tab_come_from_the_title() {
        let windows = parse_list(LIST.as_bytes()).unwrap();
        let list = tabs_of(&windows, "[2/3] vim").unwrap();
        assert_eq!(
            titles(&list),
            vec![
                ("0", "dash", false),
                ("1", "edit", true),
                ("2", "top", false)
            ]
        );
        let list = tabs_of(&windows, "[3/3] top").unwrap();
        assert!(list.tabs[2].selected);
        // One tab, no count.
        let list = tabs_of(&windows, "top").unwrap();
        assert_eq!(titles(&list), vec![("4", "top", true)]);
        // A count or title that fits no window, or a custom title.
        assert!(tabs_of(&windows, "[2/3] top").is_none());
        assert!(tabs_of(&windows, "[4/3] top").is_none());
        assert!(tabs_of(&windows, "my wezterm").is_none());
    }

    #[test]
    fn a_title_that_fits_two_windows_shows_no_tabs() {
        let mut windows = parse_list(LIST.as_bytes()).unwrap();
        windows.push(windows[1].clone());
        assert!(tabs_of(&windows, "top").is_none());
    }
}
