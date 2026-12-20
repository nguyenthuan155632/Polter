//! Sway's layout tree (`get_tree`) read into windows and outputs, in layout coordinates
//! (logical points), for window sharing and for finding the window under a point.

use polter_json::{Object, Value};

/// Workspace that holds Sway's scratchpad.
const SCRATCHPAD: &str = "__i3_scratch";

/// A rectangle in layout coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Frame {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl Frame {
    /// A frame from its edges and size.
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Frame {
        Frame {
            x,
            y,
            width,
            height,
        }
    }

    /// Whether `(x, y)` lies inside (left and top edges included, right and bottom not).
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

/// One window of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct SwayView {
    /// Sway's container id, for commands.
    pub con: i64,
    /// The ext-foreign-toplevel-list identifier (Sway 1.10 and later).
    pub identifier: Option<String>,
    pub pid: i32,
    /// Wayland app id; empty for an X client.
    pub app_id: String,
    /// X client's `WM_CLASS` instance and class; empty for a Wayland client.
    pub instance: String,
    pub class: String,
    /// Title; private, never logged.
    pub title: String,
    /// Content area.
    pub frame: Frame,
    /// What Sway draws around the content: left, right, top (title bar included), bottom.
    pub decorations: (f64, f64, f64, f64),
    pub floating: bool,
    pub fullscreen: bool,
    /// Shown: on a workspace an output shows, and not a hidden tab.
    pub visible: bool,
    pub focused: bool,
    pub in_scratchpad: bool,
    /// Name of the output whose workspace holds it.
    pub output: String,
    /// Number of its workspace; `None` for a named one or the scratchpad.
    pub workspace: Option<i64>,
}

impl SwayView {
    /// The app id, or the X class for an X client.
    pub fn app(&self) -> &str {
        if self.app_id.is_empty() {
            &self.class
        } else {
            &self.app_id
        }
    }

    /// The content area with the title bar and borders around it.
    pub fn outer(&self) -> Frame {
        let (left, right, top, bottom) = self.decorations;
        Frame::new(
            self.frame.x - left,
            self.frame.y - top,
            self.frame.width + left + right,
            self.frame.height + top + bottom,
        )
    }
}

/// One output of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct SwayScreen {
    pub name: String,
    pub bounds: Frame,
    /// Rect of the workspace shown on it: the output less its bars.
    pub usable: Option<Frame>,
    pub scale: f64,
}

/// What lies under a point of an output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SwayUnder<'a> {
    /// A window, with its title bar and borders.
    Window(&'a SwayView),
    /// The shown workspace where no window is.
    Workspace,
    /// The output outside its workspace: a bar or panel.
    Bar,
}

/// The tree as windows and outputs.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SwayLayout {
    /// Windows front to back: the focused output first, floating windows before tiled ones,
    /// the most recently focused first.
    pub views: Vec<SwayView>,
    pub screens: Vec<SwayScreen>,
}

fn rect_of(o: Option<&Object>) -> Frame {
    let Some(o) = o else {
        return Frame::default();
    };
    let v = |k: &str| o.double(k).unwrap_or(0.0);
    Frame::new(v("x"), v("y"), v("width"), v("height"))
}

/// The children of `node`, in the order its `focus` list gives (most recent first); the
/// floating ones first when `floating_first`.
fn ordered_children(node: &Object, floating_first: bool) -> Vec<(&Object, bool)> {
    let focus: Vec<i64> = node
        .array("focus")
        .map(|f| f.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let rank = |child: &Object| {
        child
            .int("id")
            .and_then(|id| focus.iter().position(|&f| f == id))
            .unwrap_or(usize::MAX)
    };
    let mut tiled: Vec<&Object> = node
        .array("nodes")
        .map(|n| n.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let mut floating: Vec<&Object> = node
        .array("floating_nodes")
        .map(|n| n.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    tiled.sort_by_key(|c| rank(c));
    floating.sort_by_key(|c| rank(c));
    let tiled = tiled.into_iter().map(|c| (c, false));
    let floating = floating.into_iter().map(|c| (c, true));
    if floating_first {
        floating.chain(tiled).collect()
    } else {
        let mut all: Vec<(&Object, bool)> = tiled.chain(floating).collect();
        all.sort_by_key(|(c, _)| rank(c));
        all
    }
}

impl SwayLayout {
    /// Reads a `get_tree` reply; nothing from a reply that is not a tree.
    pub fn parse(tree: &Value) -> SwayLayout {
        let mut layout = SwayLayout::default();
        let Some(root) = tree.as_object() else {
            return layout;
        };
        for (output, _) in ordered_children(root, false) {
            let name = output.str("name").unwrap_or_default().to_string();
            let current = output.str("current_workspace");
            let mut usable = None;
            for (workspace, _) in ordered_children(output, false) {
                let ws_name = workspace.str("name").unwrap_or_default();
                if Some(ws_name) == current {
                    usable = Some(rect_of(workspace.object("rect")));
                }
                let number = workspace.int("num").filter(|&n| n >= 0);
                let scratch = ws_name == SCRATCHPAD;
                layout.walk(workspace, &name, number, scratch, true, false);
            }
            if output.str("type") == Some("output") && !name.starts_with("__") {
                layout.screens.push(SwayScreen {
                    name,
                    bounds: rect_of(output.object("rect")),
                    usable,
                    scale: output.double("scale").filter(|s| *s > 0.0).unwrap_or(1.0),
                });
            }
        }
        layout
    }

    fn walk(
        &mut self,
        node: &Object,
        output: &str,
        workspace: Option<i64>,
        scratch: bool,
        top: bool,
        floating: bool,
    ) {
        for (child, child_floating) in ordered_children(node, top) {
            let floating = floating || child_floating;
            let is_view =
                child.contains_key("pid") && child.get("pid").is_some_and(|p| !p.is_null());
            if is_view {
                if let Some(view) = Self::read_view(child, output, workspace, scratch, floating) {
                    self.views.push(view);
                }
            }
            self.walk(child, output, workspace, scratch, false, floating);
        }
    }

    fn read_view(
        node: &Object,
        output: &str,
        workspace: Option<i64>,
        scratch: bool,
        floating: bool,
    ) -> Option<SwayView> {
        let rect = rect_of(node.object("rect"));
        let inner = rect_of(node.object("window_rect"));
        let deco = rect_of(node.object("deco_rect"));
        let title_bar = match node.str("border") {
            Some("normal") => deco.height,
            _ => 0.0,
        };
        let frame = Frame::new(
            rect.x + inner.x,
            rect.y + inner.y,
            inner.width,
            inner.height,
        );
        let decorations = (
            inner.x,
            (rect.width - inner.x - inner.width).max(0.0),
            inner.y + title_bar,
            (rect.height - inner.y - inner.height).max(0.0),
        );
        let x_property = |key: &str| {
            node.object("window_properties")
                .and_then(|p| p.str(key))
                .unwrap_or_default()
                .to_string()
        };
        Some(SwayView {
            con: node.int("id")?,
            identifier: node.str("foreign_toplevel_identifier").map(str::to_string),
            pid: node
                .int("pid")
                .and_then(|p| i32::try_from(p).ok())
                .unwrap_or(0),
            app_id: node.str("app_id").unwrap_or_default().to_string(),
            instance: x_property("instance"),
            class: x_property("class"),
            title: node.str("name").unwrap_or_default().to_string(),
            frame,
            decorations,
            floating: floating || node.str("type") == Some("floating_con"),
            fullscreen: node.int("fullscreen_mode").unwrap_or(0) != 0,
            visible: node.bool("visible").unwrap_or(false),
            focused: node.bool("focused").unwrap_or(false),
            in_scratchpad: scratch,
            output: output.to_string(),
            workspace,
        })
    }

    /// The output shown as display `display` ([`crate::output_id`] of its name).
    pub fn screen(&self, display: u32) -> Option<&SwayScreen> {
        self.screens
            .iter()
            .find(|s| crate::output_id(&s.name) == display)
    }

    /// What lies under layout point `(x, y)` of output `screen`: a full-screen window over
    /// everything, then the shown windows front to back (floating over tiled), then the
    /// workspace or, outside it, a bar. Windows of process `skip_pid` (0: none) are passed over.
    pub fn under(&self, screen: &SwayScreen, x: f64, y: f64, skip_pid: i32) -> SwayUnder<'_> {
        let shown = |v: &&SwayView| {
            v.visible
                && !v.in_scratchpad
                && v.output == screen.name
                && (skip_pid == 0 || v.pid != skip_pid)
                && v.outer().contains(x, y)
        };
        let full = self.views.iter().filter(shown).find(|v| v.fullscreen);
        if let Some(view) = full.or_else(|| self.views.iter().find(shown)) {
            return SwayUnder::Window(view);
        }
        match screen.usable {
            Some(area) if !area.contains(x, y) => SwayUnder::Bar,
            _ => SwayUnder::Workspace,
        }
    }
}

/// The layout point of normalized `(unit_x, unit_y)` of an output; `None` for a point that is
/// not a number or an output without size.
pub fn layout_point(screen: &SwayScreen, unit_x: f64, unit_y: f64) -> Option<(f64, f64)> {
    let b = screen.bounds;
    if !unit_x.is_finite() || !unit_y.is_finite() || b.width <= 0.0 || b.height <= 0.0 {
        return None;
    }
    let along = |unit: f64, start: f64, size: f64| start + unit.clamp(0.0, 1.0) * (size - 1.0);
    Some((along(unit_x, b.x, b.width), along(unit_y, b.y, b.height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One output with a bar of 30 points at the top; a tiled foot (focused), a floating
    /// XTerm over it and a tabbed pair whose second tab is hidden; a scratchpad window; a
    /// full-screen window on a second workspace.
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
               "rect": {"x": 0, "y": 55, "width": 640, "height": 745},
               "window_rect": {"x": 2, "y": 0, "width": 636, "height": 743},
               "deco_rect": {"x": 0, "y": 0, "width": 640, "height": 25},
               "nodes": [], "floating_nodes": [], "focus": []},
              {"id": 12, "type": "con", "layout": "tabbed", "name": null, "focus": [13, 14],
               "rect": {"x": 640, "y": 30, "width": 640, "height": 770},
               "nodes": [
                 {"id": 13, "type": "con", "pid": 71, "app_id": null, "name": "/srv",
                  "window_properties": {"class": "Thunar", "instance": "thunar"},
                  "border": "normal", "visible": true, "focused": false, "fullscreen_mode": 0,
                  "rect": {"x": 640, "y": 55, "width": 640, "height": 745},
                  "window_rect": {"x": 2, "y": 0, "width": 636, "height": 743},
                  "deco_rect": {"x": 0, "y": 0, "width": 320, "height": 25},
                  "nodes": [], "floating_nodes": [], "focus": []},
                 {"id": 14, "type": "con", "pid": 72, "app_id": "org.gnome.TextEditor",
                  "name": "hidden tab", "border": "normal", "visible": false,
                  "focused": false, "fullscreen_mode": 0,
                  "rect": {"x": 640, "y": 55, "width": 640, "height": 745},
                  "window_rect": {"x": 2, "y": 0, "width": 636, "height": 743},
                  "deco_rect": {"x": 320, "y": 0, "width": 320, "height": 25},
                  "nodes": [], "floating_nodes": [], "focus": []}]}],
            "floating_nodes": [
              {"id": 5, "type": "floating_con", "pid": 24, "app_id": null, "name": "first",
               "window_properties": {"class": "XTerm", "instance": "xterm"},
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

    fn layout() -> SwayLayout {
        SwayLayout::parse(&polter_json::parse(TREE.as_bytes()).unwrap())
    }

    fn view<'a>(layout: &'a SwayLayout, title: &str) -> &'a SwayView {
        layout.views.iter().find(|v| v.title == title).unwrap()
    }

    #[test]
    fn the_tree_gives_windows_front_to_back_with_their_frames() {
        let layout = layout();
        let titles: Vec<&str> = layout.views.iter().map(|v| v.title.as_str()).collect();
        assert_eq!(
            titles,
            ["first", "second", "/srv", "hidden tab", "away", "Notes"]
        );
        let first = view(&layout, "first");
        assert_eq!((first.instance.as_str(), first.app()), ("xterm", "XTerm"));
        assert_eq!(first.identifier.as_deref(), Some("aaa"));
        assert_eq!(first.frame, Frame::new(292.0, 153.0, 696.0, 494.0));
        assert_eq!(first.outer(), Frame::new(290.0, 128.0, 700.0, 521.0));
        assert!(first.floating && first.visible);
        let thunar = view(&layout, "/srv");
        assert_eq!(thunar.identifier, None);
        assert_eq!(thunar.app_id, "");
        assert_eq!(view(&layout, "second").app(), "foot");
        assert!(view(&layout, "Notes").in_scratchpad);
        assert_eq!(view(&layout, "away").workspace, Some(2));
        let screen = &layout.screens[0];
        assert_eq!(layout.screens.len(), 1);
        assert_eq!(screen.usable, Some(Frame::new(0.0, 30.0, 1280.0, 770.0)));
        assert_eq!(
            layout.screen(crate::output_id("HEADLESS-1")).unwrap().scale,
            2.0
        );
    }

    #[test]
    fn the_window_under_a_point_is_the_front_one_shown() {
        let layout = layout();
        let screen = &layout.screens[0];
        let title = |x: f64, y: f64, skip: i32| match layout.under(screen, x, y, skip) {
            SwayUnder::Window(v) => v.title.clone(),
            other => format!("{other:?}"),
        };
        // The floating XTerm over the tiled foot, its title bar included.
        assert_eq!(title(300.0, 300.0, 0), "first");
        assert_eq!(title(300.0, 130.0, 0), "first");
        assert_eq!(title(100.0, 300.0, 0), "second");
        assert_eq!(title(300.0, 300.0, 24), "second", "skipped by its pid");
        // The shown tab, not the hidden one.
        assert_eq!(title(1100.0, 400.0, 0), "/srv");
        // The bar above the workspace.
        assert_eq!(layout.under(screen, 100.0, 10.0, 0), SwayUnder::Bar);
    }

    #[test]
    fn an_empty_workspace_and_a_full_screen_window() {
        let tree = br#"{"type": "root", "nodes": [
          {"id": 3, "type": "output", "name": "HEADLESS-1", "current_workspace": "1",
           "rect": {"x": 0, "y": 0, "width": 800, "height": 600},
           "nodes": [{"id": 4, "type": "workspace", "name": "1", "num": 1,
             "rect": {"x": 0, "y": 0, "width": 800, "height": 600},
             "nodes": [], "floating_nodes": []}]}]}"#;
        let empty = SwayLayout::parse(&polter_json::parse(tree).unwrap());
        assert_eq!(
            empty.under(&empty.screens[0], 400.0, 300.0, 0),
            SwayUnder::Workspace
        );

        // Full screen goes over a floating window that would otherwise be in front.
        let mut layout = layout();
        let second = layout
            .views
            .iter_mut()
            .find(|v| v.title == "second")
            .unwrap();
        second.fullscreen = true;
        second.frame = Frame::new(0.0, 0.0, 1280.0, 800.0);
        second.decorations = (0.0, 0.0, 0.0, 0.0);
        let screen = layout.screens[0].clone();
        match layout.under(&screen, 300.0, 300.0, 0) {
            SwayUnder::Window(v) => assert_eq!(v.title, "second"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn normalized_points_land_inside_the_output() {
        let screen = SwayScreen {
            name: "X".into(),
            bounds: Frame::new(1280.0, 0.0, 800.0, 600.0),
            usable: None,
            scale: 1.0,
        };
        assert_eq!(layout_point(&screen, 0.0, 0.0), Some((1280.0, 0.0)));
        assert_eq!(layout_point(&screen, 1.0, 2.0), Some((2079.0, 599.0)));
        assert_eq!(layout_point(&screen, f64::NAN, 0.5), None);
    }

    #[test]
    fn broken_trees_give_nothing() {
        assert!(SwayLayout::parse(&polter_json::parse(b"[]").unwrap())
            .views
            .is_empty());
        let no_id = br#"{"nodes": [{"type": "output", "name": "X", "nodes": [
            {"type": "workspace", "name": "1", "nodes": [{"pid": 4}]}]}]}"#;
        let layout = SwayLayout::parse(&polter_json::parse(no_id).unwrap());
        assert!(layout.views.is_empty());
        assert_eq!(layout.screens.len(), 1);
    }
}
