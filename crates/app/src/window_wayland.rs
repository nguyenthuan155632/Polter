//! The windows of a wlroots Wayland session, as window sharing needs them.
//!
//! A window's number is the hash of its ext-foreign-toplevel-list identifier
//! (`polter_media::toplevel`), the number the capture finds it by. Wayland has no common way to
//! read or change where a window is, so:
//! - on Sway the IPC socket (`$SWAYSOCK`) gives the layout tree: frames, outputs, workspaces,
//!   focus. A window is fitted by making it floating (`floating enable`, `resize set`,
//!   `move absolute position`) and put back in the tiling when its tiled size is asked for
//!   again; raised with `focus`. Its frame is its content in layout coordinates (logical
//!   points), without the title bar and borders Sway draws.
//! - on Hyprland its IPC socket gives as much (`hypr.rs`).
//! - on other wlroots compositors the windows are listed and captured, and raised through
//!   wlr-foreign-toplevel-management; their frames are unknown, so they cannot be fitted, and
//!   the pointer cannot be aimed inside them (no protocol places input relative to a
//!   toplevel): the viewer is told only keys reach them. river and labwc have no way to ask
//!   where a window is; niri offers no ext-image-copy-capture, so no window is shared there.
//!   Neither on Wayfire (up to 0.11): it lists toplevels (ext-foreign-toplevel-list) and copies
//!   outputs, but advertises no ext-foreign-toplevel-image-capture-source, so one window
//!   cannot be captured, and its IPC frames would have nothing to serve.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polter_desktop::sway_ipc;
use polter_json::Value;

use crate::window::{Rect, WindowInfo, WindowSystem, SMALLEST_LISTED};

mod hypr;

/// Longest wait for Sway to carry out a move or resize.
const SETTLE_LIMIT: Duration = Duration::from_millis(600);
/// Wait between two readings of a window that is being moved.
const SETTLE_PAUSE: Duration = Duration::from_millis(15);
/// Size tolerance of "the window has its tiled size again", in points.
const TILED_SLOP: f64 = 2.0;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The window system of a wlroots compositor that lists toplevels and copies one of them;
/// `None` elsewhere. Sway and Hyprland get the whole of it, others the list, capture and raise.
pub(crate) fn connect() -> Option<Arc<dyn WindowSystem>> {
    if !polter_media::toplevel::offered() {
        return None;
    }
    if sway_ipc::version().is_some() {
        return Some(Arc::new(SwayWindows::new()));
    }
    if polter_desktop::hypr_ipc::running() {
        return Some(Arc::new(hypr::HyprWindows::new()));
    }
    Some(Arc::new(ToplevelWindows))
}

/// One window of Sway's tree.
#[derive(Debug, Clone, PartialEq)]
struct View {
    /// Sway's container id, for commands.
    con: i64,
    /// Window number: the hash of the toplevel identifier.
    id: u32,
    pid: i32,
    app: String,
    /// Title; private, never logged.
    title: String,
    /// Content area in layout coordinates.
    frame: Rect,
    /// What Sway draws around the content: left, right, top (title bar included), bottom.
    decorations: (f64, f64, f64, f64),
    floating: bool,
    fullscreen: bool,
    visible: bool,
    focused: bool,
    in_scratchpad: bool,
    output: String,
    workspace: Option<i64>,
}

/// One output of Sway's tree.
#[derive(Debug, Clone, PartialEq)]
struct Screen {
    name: String,
    bounds: Rect,
    /// Rect of the workspace shown on it: the output less its bars.
    usable: Option<Rect>,
    scale: f64,
}

/// Sway's tree as window sharing reads it.
#[derive(Debug, Default)]
struct Layout {
    /// Windows front to back: the focused output first, floating windows before tiled ones,
    /// the most recently focused first.
    views: Vec<View>,
    screens: Vec<Screen>,
}

fn rect_of(f: sway_ipc::Frame) -> Rect {
    Rect::new(f.x, f.y, f.width, f.height)
}

impl Layout {
    /// The shared reading of the tree (`polter_desktop::sway_ipc`), keeping the windows that
    /// have a toplevel identifier, the number capture finds them by.
    fn parse(tree: &Value) -> Layout {
        let shared = sway_ipc::SwayLayout::parse(tree);
        let views = shared
            .views
            .into_iter()
            .filter_map(|v| {
                Some(View {
                    id: polter_media::toplevel::id_of(v.identifier.as_deref()?),
                    app: v.app().to_string(),
                    con: v.con,
                    pid: v.pid,
                    title: v.title,
                    frame: rect_of(v.frame),
                    decorations: v.decorations,
                    floating: v.floating,
                    fullscreen: v.fullscreen,
                    visible: v.visible,
                    focused: v.focused,
                    in_scratchpad: v.in_scratchpad,
                    output: v.output,
                    workspace: v.workspace,
                })
            })
            .collect();
        let screens = shared
            .screens
            .into_iter()
            .map(|s| Screen {
                name: s.name,
                bounds: rect_of(s.bounds),
                usable: s.usable.map(rect_of),
                scale: s.scale,
            })
            .collect();
        Layout { views, screens }
    }

    fn view(&self, id: u32) -> Option<&View> {
        self.views.iter().find(|v| v.id == id)
    }

    fn screen(&self, display: u32) -> Option<&Screen> {
        self.screens
            .iter()
            .find(|s| polter_desktop::output_id(&s.name) == display)
    }

    /// The display a view belongs to: its output, or the first one for a window in the
    /// scratchpad.
    fn display_of(&self, view: &View) -> u32 {
        let name = match self.screens.iter().any(|s| s.name == view.output) {
            true => view.output.as_str(),
            false => self.screens.first().map_or("", |s| s.name.as_str()),
        };
        polter_desktop::output_id(name)
    }

    fn focused(&self) -> Option<&View> {
        self.views.iter().find(|v| v.focused)
    }
}

/// The commands that give a floating view the content frame `frame`: its outer size counts
/// the title bar and borders, and its position is that of the title bar's corner.
fn place_command(con: i64, frame: Rect, decorations: (f64, f64, f64, f64)) -> String {
    let (left, right, top, bottom) = decorations;
    format!(
        "[con_id={con}] resize set width {} px height {} px, move absolute position {} px {} px",
        (frame.width + left + right).round().max(1.0) as i64,
        (frame.height + top + bottom).round().max(1.0) as i64,
        (frame.x - left).round() as i64,
        (frame.y - top).round() as i64,
    )
}

fn same_frame(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() < 0.5
        && (a.y - b.y).abs() < 0.5
        && (a.width - b.width).abs() < 0.5
        && (a.height - b.height).abs() < 0.5
}

/// Sway, through its IPC socket.
pub(crate) struct SwayWindows {
    /// Frames of windows this host made floating to fit them, as they were in the tiling.
    tiled: Mutex<HashMap<u32, Rect>>,
    own_pid: i32,
}

impl SwayWindows {
    fn new() -> SwayWindows {
        SwayWindows {
            tiled: Mutex::new(HashMap::new()),
            own_pid: i32::try_from(std::process::id()).unwrap_or(0),
        }
    }

    fn layout(&self) -> Layout {
        sway_ipc::tree()
            .map(|tree| Layout::parse(&tree))
            .unwrap_or_default()
    }

    fn info(&self, layout: &Layout, view: &View) -> WindowInfo {
        WindowInfo {
            id: view.id,
            pid: view.pid,
            app: view.app.clone(),
            title: view.title.clone(),
            frame: view.frame,
            display: layout.display_of(view),
            on_screen: view.visible && !view.in_scratchpad,
        }
    }

    fn is_own(&self, view: &View) -> bool {
        self.own_pid != 0 && view.pid == self.own_pid
    }

    fn frame_of(&self, id: u32) -> Option<Rect> {
        self.layout().view(id).map(|v| v.frame)
    }

    /// Waits for Sway to change a window that was at `before`: until it is at `target`, or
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

    /// Puts a window this host made floating back in the tiling.
    fn tile_again(&self, view: &View) -> Option<Rect> {
        sway_ipc::run(&format!("[con_id={}] floating disable", view.con)).ok()?;
        lock(&self.tiled).remove(&view.id);
        self.settle(view.id, view.frame, None)
    }
}

impl WindowSystem for SwayWindows {
    fn list(&self) -> Vec<WindowInfo> {
        let layout = self.layout();
        layout
            .views
            .iter()
            .filter(|v| {
                v.visible
                    && !v.in_scratchpad
                    && !self.is_own(v)
                    && !v.app.is_empty()
                    && v.frame.width >= SMALLEST_LISTED
                    && v.frame.height >= SMALLEST_LISTED
            })
            .map(|v| self.info(&layout, v))
            .collect()
    }

    fn window(&self, id: u32) -> Option<WindowInfo> {
        let layout = self.layout();
        let view = layout.view(id)?;
        Some(self.info(&layout, view))
    }

    fn visible_area(&self, display: u32) -> Option<Rect> {
        let layout = self.layout();
        let screen = layout.screen(display)?;
        Some(screen.usable.unwrap_or(screen.bounds))
    }

    /// The display's usable area less the title bar and borders the window has.
    fn fit_area(&self, window: &WindowInfo) -> Option<Rect> {
        let layout = self.layout();
        let screen = layout.screen(window.display)?;
        let area = screen.usable.unwrap_or(screen.bounds);
        let (left, right, top, bottom) = layout
            .view(window.id)
            .map_or((0.0, 0.0, 0.0, 0.0), |v| v.decorations);
        let fitted = Rect::new(
            area.x + left,
            area.y + top,
            area.width - left - right,
            area.height - top - bottom,
        );
        (fitted.width > 0.0 && fitted.height > 0.0).then_some(fitted)
    }

    fn display_bounds(&self, display: u32) -> Option<Rect> {
        self.layout().screen(display).map(|s| s.bounds)
    }

    /// Pixels per layout point: the output's scale.
    fn display_scale(&self, display: u32) -> Option<f64> {
        self.layout().screen(display).map(|s| s.scale)
    }

    fn can_arrange(&self) -> bool {
        true
    }

    fn is_full_screen(&self, window: &WindowInfo) -> bool {
        self.layout().view(window.id).is_some_and(|v| v.fullscreen)
    }

    fn set_frame(&self, window: &WindowInfo, frame: Rect) -> Option<Rect> {
        let layout = self.layout();
        let view = layout.view(window.id)?.clone();
        if view.fullscreen {
            return None;
        }
        // Its tiled size asked for again (a restore): back into the tiling.
        let tiled = lock(&self.tiled).get(&view.id).copied();
        if let Some(tiled) = tiled {
            let back = (frame.width - tiled.width).abs() <= TILED_SLOP
                && (frame.height - tiled.height).abs() <= TILED_SLOP;
            if back && view.floating {
                return self.tile_again(&view);
            }
        }
        let mut view = view;
        if !view.floating {
            sway_ipc::run(&format!("[con_id={}] floating enable", view.con)).ok()?;
            lock(&self.tiled).entry(view.id).or_insert(view.frame);
            // The window takes its floating size in its own time; a resize sent before it
            // has would be undone by it. Floating windows may have other borders too.
            self.settle(view.id, view.frame, None)?;
            if let Some(floating) = self.layout().view(view.id) {
                view = floating.clone();
            }
        }
        sway_ipc::run(&place_command(view.con, frame, view.decorations)).ok()?;
        let mut after = self.settle(view.id, view.frame, Some(frame))?;
        // A size the window was still busy taking may have come after the one asked for:
        // asked once more.
        if !after.width.eq(&frame.width) || !after.height.eq(&frame.height) {
            sway_ipc::run(&place_command(view.con, frame, view.decorations)).ok()?;
            after = self.settle(view.id, after, Some(frame))?;
        }
        // Borders that are not what the tree said: asked once more with the difference.
        let (dx, dy) = (frame.x - after.x, frame.y - after.y);
        if dx.abs() >= 1.0 || dy.abs() >= 1.0 {
            let moved = format!(
                "[con_id={}] move absolute position {} px {} px",
                view.con,
                (frame.x - view.decorations.0 + dx).round() as i64,
                (frame.y - view.decorations.2 + dy).round() as i64,
            );
            if sway_ipc::run(&moved).is_ok() {
                let wanted = Rect::new(frame.x, frame.y, after.width, after.height);
                after = self.settle(view.id, after, Some(wanted))?;
            }
        }
        // Unchanged is an answer too: a terminal may keep to its character cells.
        Some(after)
    }

    fn front_window(&self) -> Option<(u32, i32, Rect)> {
        let layout = self.layout();
        let view = layout.focused().filter(|v| !self.is_own(v))?;
        Some((view.id, view.pid, view.frame))
    }

    fn raise(&self, window: &WindowInfo) -> bool {
        let layout = self.layout();
        let Some(view) = layout.view(window.id) else {
            return false;
        };
        if view.in_scratchpad {
            let _ = sway_ipc::run(&format!("[con_id={}] scratchpad show", view.con));
        }
        sway_ipc::run(&format!("[con_id={}] focus", view.con)).is_ok()
    }

    /// The focused window is this one or another of its process.
    fn is_active(&self, window: &WindowInfo) -> bool {
        let layout = self.layout();
        layout
            .focused()
            .is_some_and(|f| f.id == window.id || (f.pid != 0 && f.pid == window.pid))
    }

    /// On a workspace not shown, or in the scratchpad.
    fn is_set_aside(&self, window: &WindowInfo) -> bool {
        self.layout()
            .view(window.id)
            .is_some_and(|v| !v.visible || v.in_scratchpad)
    }

    fn spaces(&self, window: &WindowInfo) -> Option<Vec<u64>> {
        let workspace = self.layout().view(window.id)?.workspace?;
        Some(vec![u64::try_from(workspace).ok()?])
    }

    fn app_id(&self, window: &WindowInfo) -> Option<String> {
        let layout = self.layout();
        let app = &layout.view(window.id)?.app;
        (!app.is_empty()).then(|| app.clone())
    }
}

/// A wlroots compositor other than Sway: windows are listed, captured and raised; where they
/// are is not known, so they are never fitted and their frames are empty.
pub(crate) struct ToplevelWindows;

impl ToplevelWindows {
    fn outputs() -> Vec<polter_desktop::Output> {
        polter_desktop::outputs().unwrap_or_default()
    }

    fn info(toplevel: polter_media::toplevel::Toplevel, display: u32) -> WindowInfo {
        WindowInfo {
            id: toplevel.id,
            pid: 0,
            app: toplevel.app_id,
            title: toplevel.title,
            frame: Rect::default(),
            display,
            on_screen: true,
        }
    }

    fn primary() -> u32 {
        let outputs = Self::outputs();
        outputs
            .iter()
            .find(|o| o.primary)
            .or(outputs.first())
            .map_or(0, |o| o.id)
    }

    fn toplevels() -> Vec<polter_media::toplevel::Toplevel> {
        polter_media::toplevel::list().unwrap_or_default()
    }
}

impl WindowSystem for ToplevelWindows {
    fn list(&self) -> Vec<WindowInfo> {
        let display = Self::primary();
        Self::toplevels()
            .into_iter()
            .filter(|t| !t.app_id.is_empty())
            .map(|t| Self::info(t, display))
            .collect()
    }

    fn window(&self, id: u32) -> Option<WindowInfo> {
        let toplevel = Self::toplevels().into_iter().find(|t| t.id == id)?;
        Some(Self::info(toplevel, Self::primary()))
    }

    fn visible_area(&self, display: u32) -> Option<Rect> {
        self.display_bounds(display)
    }

    fn display_bounds(&self, display: u32) -> Option<Rect> {
        let outputs = Self::outputs();
        let o = outputs.iter().find(|o| o.id == display)?;
        Some(Rect::new(
            f64::from(o.x),
            f64::from(o.y),
            f64::from(o.width),
            f64::from(o.height),
        ))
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

    /// The activated window, when the compositor says which one it is.
    fn front_window(&self) -> Option<(u32, i32, Rect)> {
        Self::toplevels()
            .into_iter()
            .find(|t| t.activated == Some(true))
            .map(|t| (t.id, 0, Rect::default()))
    }

    fn raise(&self, window: &WindowInfo) -> bool {
        polter_media::toplevel::activate(window.id)
    }

    fn is_active(&self, window: &WindowInfo) -> bool {
        Self::toplevels()
            .into_iter()
            .find(|t| t.id == window.id)
            .is_some_and(|t| t.activated != Some(false))
    }

    fn app_id(&self, window: &WindowInfo) -> Option<String> {
        (!window.app.is_empty()).then(|| window.app.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree as Sway 1.11 gives it: one output with a bar of 30 points at the top, a tiled
    /// foot and a floating one, the tiled one focused; a scratchpad window; a second workspace.
    const TREE: &str = r#"{
      "id": 1, "type": "root", "name": "root", "focus": [3, 2],
      "nodes": [
        {"id": 2, "type": "output", "name": "__i3", "focus": [9],
         "nodes": [{"id": 9, "type": "workspace", "name": "__i3_scratch", "num": -1,
           "rect": {"x": 0, "y": 0, "width": 1280, "height": 800}, "focus": [10], "nodes": [],
           "floating_nodes": [
             {"id": 10, "type": "floating_con", "pid": 77, "app_id": "notes", "name": "Notes",
              "foreign_toplevel_identifier": "ccc", "border": "normal", "visible": false,
              "focused": false, "fullscreen_mode": 0,
              "rect": {"x": 100, "y": 125, "width": 400, "height": 300},
              "window_rect": {"x": 2, "y": 0, "width": 396, "height": 298},
              "deco_rect": {"x": 100, "y": 100, "width": 400, "height": 25},
              "nodes": [], "floating_nodes": [], "focus": []}]}]},
        {"id": 3, "type": "output", "name": "HEADLESS-1", "current_workspace": "1",
         "scale": 2.0, "rect": {"x": 0, "y": 0, "width": 1280, "height": 800}, "focus": [4, 8],
         "nodes": [
           {"id": 4, "type": "workspace", "name": "1", "num": 1, "focus": [6, 5],
            "rect": {"x": 0, "y": 30, "width": 1280, "height": 770},
            "nodes": [
              {"id": 6, "type": "con", "pid": 70, "app_id": "foot", "name": "second",
               "foreign_toplevel_identifier": "bbb", "border": "normal", "visible": true,
               "focused": true, "fullscreen_mode": 0,
               "rect": {"x": 0, "y": 55, "width": 1280, "height": 745},
               "window_rect": {"x": 2, "y": 0, "width": 1276, "height": 743},
               "deco_rect": {"x": 0, "y": 0, "width": 1280, "height": 25},
               "nodes": [], "floating_nodes": [], "focus": []}],
            "floating_nodes": [
              {"id": 5, "type": "floating_con", "pid": 24, "app_id": "", "name": "first",
               "window_properties": {"class": "XTerm"},
               "foreign_toplevel_identifier": "aaa", "border": "normal", "visible": true,
               "focused": false, "fullscreen_mode": 0,
               "rect": {"x": 290, "y": 153, "width": 700, "height": 496},
               "window_rect": {"x": 2, "y": 0, "width": 696, "height": 494},
               "deco_rect": {"x": 290, "y": 128, "width": 700, "height": 25},
               "nodes": [], "floating_nodes": [], "focus": []}]},
           {"id": 8, "type": "workspace", "name": "2", "num": 2, "focus": [11],
            "rect": {"x": 0, "y": 30, "width": 1280, "height": 770},
            "nodes": [
              {"id": 11, "type": "con", "pid": 90, "app_id": "foot", "name": "away",
               "foreign_toplevel_identifier": "ddd", "border": "pixel", "visible": false,
               "focused": false, "fullscreen_mode": 1,
               "rect": {"x": 0, "y": 30, "width": 1280, "height": 770},
               "window_rect": {"x": 0, "y": 0, "width": 1280, "height": 770},
               "deco_rect": {"x": 0, "y": 0, "width": 0, "height": 0},
               "nodes": [], "floating_nodes": [], "focus": []}],
            "floating_nodes": []}]}]
    }"#;

    fn layout() -> Layout {
        Layout::parse(&polter_json::parse(TREE.as_bytes()).unwrap())
    }

    fn id(identifier: &str) -> u32 {
        polter_media::toplevel::id_of(identifier)
    }

    #[test]
    fn the_tree_gives_windows_front_to_back_with_their_content_frames() {
        let layout = layout();
        let titles: Vec<&str> = layout.views.iter().map(|v| v.title.as_str()).collect();
        // The focused output first; on a workspace the floating window over the tiled ones.
        assert_eq!(titles, ["first", "second", "away", "Notes"]);
        let first = layout.view(id("aaa")).unwrap();
        assert_eq!(first.con, 5);
        assert_eq!(first.app, "XTerm", "an X client is named by its class");
        assert_eq!(first.frame, Rect::new(292.0, 153.0, 696.0, 494.0));
        assert_eq!(first.decorations, (2.0, 2.0, 25.0, 2.0));
        assert!(first.floating && first.visible && !first.focused);
        let second = layout.view(id("bbb")).unwrap();
        assert_eq!(second.frame, Rect::new(2.0, 55.0, 1276.0, 743.0));
        assert!(!second.floating && second.focused);
        assert_eq!(layout.focused().unwrap().id, id("bbb"));
        let away = layout.view(id("ddd")).unwrap();
        assert!(away.fullscreen && !away.visible);
        assert_eq!(away.workspace, Some(2));
        assert_eq!(away.decorations, (0.0, 0.0, 0.0, 0.0));
        let notes = layout.view(id("ccc")).unwrap();
        assert!(notes.in_scratchpad);
        assert_eq!(notes.workspace, None);
    }

    #[test]
    fn outputs_give_the_display_its_usable_area_and_scale() {
        let layout = layout();
        assert_eq!(
            layout.screens.len(),
            1,
            "the scratchpad's output is not a display"
        );
        let display = polter_desktop::output_id("HEADLESS-1");
        let screen = layout.screen(display).unwrap();
        assert_eq!(screen.bounds, Rect::new(0.0, 0.0, 1280.0, 800.0));
        assert_eq!(screen.usable, Some(Rect::new(0.0, 30.0, 1280.0, 770.0)));
        assert_eq!(screen.scale, 2.0);
        // A scratchpad window belongs to the first display.
        assert_eq!(layout.display_of(layout.view(id("ccc")).unwrap()), display);
        assert_eq!(layout.display_of(layout.view(id("aaa")).unwrap()), display);
    }

    #[test]
    fn a_frame_is_asked_for_by_its_outer_box() {
        assert_eq!(
            place_command(5, Rect::new(292.0, 153.0, 400.0, 600.0), (2.0, 2.0, 25.0, 2.0)),
            "[con_id=5] resize set width 404 px height 627 px, move absolute position 290 px 128 px"
        );
    }

    #[test]
    fn broken_trees_give_nothing() {
        assert!(Layout::parse(&polter_json::parse(b"[]").unwrap())
            .views
            .is_empty());
        let no_identifier = br#"{"nodes": [{"type": "output", "name": "X", "nodes": [
            {"type": "workspace", "name": "1", "nodes": [{"id": 3, "pid": 4}]}]}]}"#;
        let layout = Layout::parse(&polter_json::parse(no_identifier).unwrap());
        assert!(layout.views.is_empty());
        assert_eq!(layout.screens.len(), 1);
    }
}
