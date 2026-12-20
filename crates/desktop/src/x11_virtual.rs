//! Virtual displays on X11, by one of two routes, picked by what the server offers:
//!
//! - A spare output: a disconnected output with a free CRTC (`VIRTUAL1` of the intel driver,
//!   an unused connector of the modesetting driver) gets a new mode named after the display
//!   and is placed right of the other outputs.
//! - A wider screen: a server with no monitor behind it and a single output (Xvfb, Xvnc) gets
//!   a wider mode on that output, and RandR 1.5 monitors split it into the original part and
//!   the virtual one, so window managers see two monitors.
//!
//! In both the virtual part lies inside a CRTC, so the pointer can reach it (the server keeps
//! the pointer inside the CRTCs: a monitor declared on screen space beyond them is out of its
//! reach). What is made carries the display's name, so a later run finds and removes what a
//! crashed one left behind.

use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::ConnectionExt as _;

use crate::output_id;

/// Largest side of a virtual display in pixels.
pub(crate) const LARGEST_SIDE: u32 = 8192;

/// Name of the monitor over the original part of a widened output.
fn main_monitor_name() -> String {
    format!("{} Main", polter_brand::APP_NAME)
}

/// Name of the mode of a spare output.
pub(crate) fn spare_mode_name(name: &str, width: u32, height: u32) -> String {
    format!("{name} {width}x{height}")
}

/// Whether `mode` is a mode [`spare_mode_name`] gave display `name`.
pub(crate) fn is_spare_mode(mode: &str, name: &str) -> bool {
    mode.strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(' '))
        .and_then(parse_size)
        .is_some()
}

/// Name of the widened mode of an output whose original mode is `original`.
pub(crate) fn wide_mode_name(original: u32, width: u32, height: u32) -> String {
    format!(
        "{} Wide {original:x} {width}x{height}",
        polter_brand::APP_NAME
    )
}

/// Original mode id kept in the name of a widened mode.
pub(crate) fn wide_original(mode: &str) -> Option<u32> {
    let rest = mode
        .strip_prefix(polter_brand::APP_NAME)?
        .strip_prefix(" Wide ")?;
    let (original, size) = rest.split_once(' ')?;
    parse_size(size)?;
    u32::from_str_radix(original, 16).ok()
}

fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

/// Whether an output belongs to a server with no monitor behind it, whose single output may be
/// widened: Xvfb names it `screen`, TigerVNC `VNC-0`.
pub(crate) fn frameless_output(name: &str) -> bool {
    name == "screen" || name.starts_with("VNC-")
}

/// Timings of a 60 Hz mode of the given size, with small blanking as virtual outputs need.
pub(crate) fn mode_info(width: u32, height: u32) -> randr::ModeInfo {
    let (w, h) = (width as u16, height as u16);
    let htotal = w.saturating_add(160);
    let vtotal = h.saturating_add(30);
    randr::ModeInfo {
        id: 0,
        width: w,
        height: h,
        dot_clock: u32::from(htotal) * u32::from(vtotal) * 60,
        hsync_start: w.saturating_add(48),
        hsync_end: w.saturating_add(80),
        htotal,
        hskew: 0,
        vsync_start: h.saturating_add(3),
        vsync_end: h.saturating_add(8),
        vtotal,
        name_len: 0,
        mode_flags: randr::ModeFlag::HSYNC_POSITIVE | randr::ModeFlag::VSYNC_NEGATIVE,
    }
}

/// Places the virtual parts of a widened output left to right after its original part:
/// their left edges and the whole size.
pub(crate) fn wide_layout(original: (u32, u32), parts: &[(u32, u32)]) -> (Vec<u32>, (u32, u32)) {
    let mut x = original.0;
    let mut height = original.1;
    let mut lefts = Vec::with_capacity(parts.len());
    for &(w, h) in parts {
        lefts.push(x);
        x += w;
        height = height.max(h);
    }
    (lefts, (x, height))
}

/// Millimetres of `px` pixels at 96 dpi.
fn millimetres(px: u32) -> u32 {
    px * 254 / 960
}

type Conn = x11rb::rust_connection::RustConnection;

fn err(e: impl std::fmt::Display) -> String {
    format!("RandR: {e}")
}

/// RandR state of the screen.
struct Snapshot {
    root: u32,
    res: randr::GetScreenResourcesCurrentReply,
    /// Mode names, by position in `res.modes`.
    mode_names: Vec<String>,
    outputs: Vec<(u32, String, randr::GetOutputInfoReply)>,
    crtcs: Vec<(u32, randr::GetCrtcInfoReply)>,
    monitors: Vec<(String, randr::MonitorInfo)>,
    largest: (u32, u32),
    smallest: (u32, u32),
}

impl Snapshot {
    fn read(conn: &Conn, root: u32) -> Result<Snapshot, String> {
        if conn
            .extension_information(randr::X11_EXTENSION_NAME)
            .map_err(err)?
            .is_none()
        {
            return Err("This X server has no RandR extension.".into());
        }
        let version = conn
            .randr_query_version(1, 5)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        if (version.major_version, version.minor_version) < (1, 5) {
            return Err("This X server is older than RandR 1.5.".into());
        }
        let res = conn
            .randr_get_screen_resources_current(root)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        let mut mode_names = Vec::with_capacity(res.modes.len());
        let mut at = 0usize;
        for m in &res.modes {
            let end = (at + usize::from(m.name_len)).min(res.names.len());
            mode_names.push(String::from_utf8_lossy(&res.names[at..end]).into_owned());
            at = end;
        }
        let mut outputs = Vec::new();
        for &o in &res.outputs {
            let info = conn
                .randr_get_output_info(o, res.config_timestamp)
                .map_err(err)?
                .reply()
                .map_err(err)?;
            let name = String::from_utf8_lossy(&info.name).into_owned();
            outputs.push((o, name, info));
        }
        let mut crtcs = Vec::new();
        for &c in &res.crtcs {
            let info = conn
                .randr_get_crtc_info(c, res.config_timestamp)
                .map_err(err)?
                .reply()
                .map_err(err)?;
            crtcs.push((c, info));
        }
        let mut monitors = Vec::new();
        for m in conn
            .randr_get_monitors(root, false)
            .map_err(err)?
            .reply()
            .map_err(err)?
            .monitors
        {
            let name = conn
                .get_atom_name(m.name)
                .map_err(err)?
                .reply()
                .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                .unwrap_or_default();
            monitors.push((name, m));
        }
        let range = conn
            .randr_get_screen_size_range(root)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        Ok(Snapshot {
            root,
            res,
            mode_names,
            outputs,
            crtcs,
            monitors,
            largest: (u32::from(range.max_width), u32::from(range.max_height)),
            smallest: (u32::from(range.min_width), u32::from(range.min_height)),
        })
    }

    fn mode_name(&self, id: u32) -> Option<&str> {
        let i = self.res.modes.iter().position(|m| m.id == id)?;
        self.mode_names.get(i).map(String::as_str)
    }

    fn mode_by_name(&self, name: &str) -> Option<u32> {
        let i = self.mode_names.iter().position(|n| n == name)?;
        self.res.modes.get(i).map(|m| m.id)
    }

    fn crtc(&self, id: u32) -> Option<&randr::GetCrtcInfoReply> {
        self.crtcs.iter().find(|(c, _)| *c == id).map(|(_, i)| i)
    }

    fn active_crtcs(&self) -> impl Iterator<Item = &(u32, randr::GetCrtcInfoReply)> {
        self.crtcs.iter().filter(|(_, c)| c.mode != 0)
    }

    /// Size that holds every active CRTC but `skip`, plus `extra`.
    fn needed(&self, skip: Option<u32>, extra: Option<(i32, i32, u32, u32)>) -> (u32, u32) {
        let mut need = (0u32, 0u32);
        let rects = self
            .active_crtcs()
            .filter(|(c, _)| Some(*c) != skip)
            .map(|(_, c)| {
                (
                    i32::from(c.x),
                    i32::from(c.y),
                    u32::from(c.width),
                    u32::from(c.height),
                )
            })
            .chain(extra);
        for (x, y, w, h) in rects {
            need.0 = need.0.max(u32::try_from(x).unwrap_or(0) + w);
            need.1 = need.1.max(u32::try_from(y).unwrap_or(0) + h);
        }
        (need.0.max(self.smallest.0), need.1.max(self.smallest.1))
    }

    /// Right edge of the desktop.
    fn right_edge(&self) -> u32 {
        self.active_crtcs()
            .map(|(_, c)| u32::try_from(i32::from(c.x)).unwrap_or(0) + u32::from(c.width))
            .max()
            .unwrap_or(0)
    }

    /// The spare output that carries display `name`: output, its name and its CRTC.
    fn spare_of(&self, name: &str) -> Option<(u32, &str, u32)> {
        self.outputs.iter().find_map(|(o, oname, info)| {
            let crtc = self.crtc(info.crtc)?;
            let mode = self.mode_name(crtc.mode)?;
            is_spare_mode(mode, name).then_some((*o, oname.as_str(), info.crtc))
        })
    }

    /// A disconnected output with a free CRTC, `VIRTUAL` outputs first.
    fn free_spare(&self) -> Option<(u32, &str, u32)> {
        let mut best: Option<(u32, &str, u32)> = None;
        for (o, name, info) in &self.outputs {
            if info.connection == randr::Connection::CONNECTED || info.crtc != 0 {
                continue;
            }
            let Some(&crtc) = info.crtcs.iter().find(|&&c| {
                self.crtc(c)
                    .is_some_and(|ci| ci.mode == 0 && ci.outputs.is_empty())
            }) else {
                continue;
            };
            let virtual_first = name.starts_with("VIRTUAL");
            if best.is_none() || virtual_first {
                best = Some((*o, name.as_str(), crtc));
            }
            if virtual_first {
                break;
            }
        }
        best
    }

    /// The widened output, when there is one: output, CRTC and its original mode.
    fn widened(&self) -> Option<Wide> {
        let (_, main) = self
            .monitors
            .iter()
            .find(|(n, m)| *n == main_monitor_name() && m.outputs.len() == 1)?;
        let output = main.outputs[0];
        let (_, _, info) = self.outputs.iter().find(|(o, _, _)| *o == output)?;
        let crtc = self.crtc(info.crtc)?;
        let original = wide_original(self.mode_name(crtc.mode)?)?;
        let m = self.res.modes.iter().find(|m| m.id == original)?;
        Some(Wide {
            output,
            crtc: info.crtc,
            mode: crtc.mode,
            original,
            original_size: (u32::from(m.width), u32::from(m.height)),
        })
    }

    /// The single output of a frameless server that may be widened.
    fn widenable(&self) -> Option<Wide> {
        let mut active = self.active_crtcs();
        let (id, crtc) = active.next()?;
        if active.next().is_some()
            || crtc.outputs.len() != 1
            || crtc.rotation != randr::Rotation::ROTATE0
            || (crtc.x, crtc.y) != (0, 0)
        {
            return None;
        }
        let output = crtc.outputs[0];
        let (_, name, _) = self.outputs.iter().find(|(o, _, _)| *o == output)?;
        frameless_output(name).then_some(Wide {
            output,
            crtc: *id,
            mode: crtc.mode,
            original: crtc.mode,
            original_size: (u32::from(crtc.width), u32::from(crtc.height)),
        })
    }

    /// Virtual parts of the widened output, left to right: name, size.
    fn wide_parts(&self, names: &[String]) -> Vec<(String, (u32, u32), i16)> {
        let mut parts: Vec<_> = self
            .monitors
            .iter()
            .filter(|(n, m)| m.outputs.is_empty() && names.contains(n))
            .map(|(n, m)| (n.clone(), (u32::from(m.width), u32::from(m.height)), m.x))
            .collect();
        parts.sort_by_key(|p| p.2);
        parts
    }
}

/// A widened output.
struct Wide {
    output: u32,
    crtc: u32,
    /// Mode it has now.
    mode: u32,
    /// Mode it had before it was widened.
    original: u32,
    original_size: (u32, u32),
}

fn connect() -> Result<(Conn, u32), String> {
    let (conn, n) =
        x11rb::connect(None).map_err(|e| format!("Cannot connect to the X server: {e}"))?;
    let root = conn
        .setup()
        .roots
        .get(n)
        .map(|s| s.root)
        .ok_or("The X server reported no screen")?;
    Ok((conn, root))
}

fn resize(conn: &Conn, snap: &Snapshot, (w, h): (u32, u32)) -> Result<(), String> {
    conn.randr_set_screen_size(
        snap.root,
        w as u16,
        h as u16,
        millimetres(w),
        millimetres(h),
    )
    .map_err(err)?
    .check()
    .map_err(err)
}

fn screen_size(conn: &Conn, root: u32) -> Result<(u32, u32), String> {
    let g = conn.get_geometry(root).map_err(err)?.reply().map_err(err)?;
    Ok((u32::from(g.width), u32::from(g.height)))
}

fn make_mode(conn: &Conn, snap: &Snapshot, name: &str, w: u32, h: u32) -> Result<u32, String> {
    if let Some(id) = snap.mode_by_name(name) {
        return Ok(id);
    }
    let mut info = mode_info(w, h);
    // The server takes the name's length from the mode, not from the request.
    info.name_len = name.len() as u16;
    Ok(conn
        .randr_create_mode(snap.root, info, name.as_bytes())
        .map_err(err)?
        .reply()
        .map_err(err)?
        .mode)
}

fn drop_mode(conn: &Conn, output: u32, mode: u32) {
    let _ = conn
        .randr_delete_output_mode(output, mode)
        .map(|c| c.check());
    let _ = conn.randr_destroy_mode(mode).map(|c| c.check());
}

fn set_crtc(
    conn: &Conn,
    snap: &Snapshot,
    crtc: u32,
    (x, y): (i16, i16),
    mode: u32,
    outputs: &[u32],
) -> Result<(), String> {
    let reply = conn
        .randr_set_crtc_config(
            crtc,
            x11rb::CURRENT_TIME,
            snap.res.config_timestamp,
            x,
            y,
            mode,
            randr::Rotation::ROTATE0,
            outputs,
        )
        .map_err(err)?
        .reply()
        .map_err(err)?;
    if reply.status == randr::SetConfig::SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "The X server refused the display mode ({:?}).",
            reply.status
        ))
    }
}

fn atom(conn: &Conn, name: &str) -> Result<u32, String> {
    Ok(conn
        .intern_atom(false, name.as_bytes())
        .map_err(err)?
        .reply()
        .map_err(err)?
        .atom)
}

fn set_monitor(
    conn: &Conn,
    root: u32,
    name: &str,
    (x, y, w, h): (u32, u32, u32, u32),
    outputs: Vec<u32>,
    primary: bool,
) -> Result<(), String> {
    let name = atom(conn, name)?;
    // The server refuses to replace a monitor without outputs: it goes first.
    let _ = conn.randr_delete_monitor(root, name).map(|c| c.check());
    let info = randr::MonitorInfo {
        name,
        primary,
        automatic: false,
        x: x as i16,
        y: y as i16,
        width: w as u16,
        height: h as u16,
        width_in_millimeters: millimetres(w),
        height_in_millimeters: millimetres(h),
        outputs,
    };
    conn.randr_set_monitor(root, info)
        .map_err(err)?
        .check()
        .map_err(err)
}

fn delete_monitor(conn: &Conn, root: u32, name: &str) {
    if let Ok(a) = atom(conn, name) {
        let _ = conn.randr_delete_monitor(root, a).map(|c| c.check());
    }
}

/// Whether this X server can make a virtual display.
pub(crate) fn offered() -> bool {
    let Ok((conn, root)) = connect() else {
        return false;
    };
    let Ok(snap) = Snapshot::read(&conn, root) else {
        return false;
    };
    // Xvfb cannot grow past the size it started with: it needs room to the right.
    snap.widened().is_some()
        || snap.free_spare().is_some()
        || snap
            .widenable()
            .is_some_and(|w| snap.largest.0 > w.original_size.0)
}

/// Output id of virtual display `name`, when it exists.
pub(crate) fn find(name: &str, names: &[String]) -> Option<u32> {
    let (conn, root) = connect().ok()?;
    let snap = Snapshot::read(&conn, root).ok()?;
    if let Some((_, oname, _)) = snap.spare_of(name) {
        return Some(output_id(oname));
    }
    snap.widened()?;
    snap.wide_parts(names)
        .iter()
        .any(|(n, _, _)| n == name)
        .then(|| output_id(name))
}

/// Makes virtual display `name` of `width` x `height` pixels, or resizes it; its output id.
/// `names` are every virtual display name, so the parts of a widened output are told apart.
pub(crate) fn add(name: &str, names: &[String], width: u32, height: u32) -> Result<u32, String> {
    if !(1..=LARGEST_SIDE).contains(&width) || !(1..=LARGEST_SIDE).contains(&height) {
        return Err(format!(
            "Display dimensions must be between 1 and {LARGEST_SIDE} pixels per side."
        ));
    }
    let (conn, root) = connect()?;
    let snap = Snapshot::read(&conn, root)?;
    let id = if let Some((output, oname, crtc)) = snap.spare_of(name) {
        let oname = oname.to_string();
        resize_spare(&conn, &snap, name, output, crtc, width, height)?;
        output_id(&oname)
    } else if let Some(wide) = snap.widened() {
        let mut parts = snap.wide_parts(names);
        match parts.iter_mut().find(|p| p.0 == name) {
            Some(p) => p.1 = (width, height),
            None => parts.push((name.to_string(), (width, height), i16::MAX)),
        }
        set_wide(&conn, &snap, &wide, names, &parts)?;
        output_id(name)
    } else if let Some((output, oname, crtc)) = snap.free_spare() {
        let oname = oname.to_string();
        make_spare(&conn, &snap, name, output, crtc, width, height)?;
        output_id(&oname)
    } else if let Some(wide) = snap.widenable() {
        set_wide(
            &conn,
            &snap,
            &wide,
            names,
            &[(name.to_string(), (width, height), 0)],
        )?;
        output_id(name)
    } else {
        return Err(
            "This X server has no free output for a virtual display (it needs a disconnected \
             output with a free CRTC, or Xvfb or Xvnc)."
                .into(),
        );
    };
    conn.flush().map_err(err)?;
    Ok(id)
}

/// Removes virtual display `name`; nothing to do when it does not exist.
pub(crate) fn remove(name: &str, names: &[String]) -> Result<(), String> {
    let (conn, root) = connect()?;
    let snap = Snapshot::read(&conn, root)?;
    if let Some((output, _, crtc)) = snap.spare_of(name) {
        let mode = snap.crtc(crtc).map(|c| c.mode).unwrap_or(0);
        set_crtc(&conn, &snap, crtc, (0, 0), 0, &[])?;
        drop_mode(&conn, output, mode);
        let need = snap.needed(Some(crtc), None);
        if need != screen_size(&conn, root)? {
            resize(&conn, &snap, need)?;
        }
    } else if let Some(wide) = snap.widened() {
        let parts: Vec<_> = snap
            .wide_parts(names)
            .into_iter()
            .filter(|p| p.0 != name)
            .collect();
        delete_monitor(&conn, root, name);
        set_wide(&conn, &snap, &wide, names, &parts)?;
    } else {
        // A monitor left on its own, without a widened output under it.
        if snap.monitors.iter().any(|(n, _)| n == name) {
            delete_monitor(&conn, root, name);
        }
    }
    conn.flush().map_err(err)
}

fn make_spare(
    conn: &Conn,
    snap: &Snapshot,
    name: &str,
    output: u32,
    crtc: u32,
    w: u32,
    h: u32,
) -> Result<(), String> {
    let x = snap.right_edge();
    let need = snap.needed(None, Some((x as i32, 0, w, h)));
    if need.0 > snap.largest.0 || need.1 > snap.largest.1 || x > i16::MAX as u32 {
        return Err(format!(
            "The X screen cannot grow to {}x{} (largest {}x{}).",
            need.0, need.1, snap.largest.0, snap.largest.1
        ));
    }
    let mode = make_mode(conn, snap, &spare_mode_name(name, w, h), w, h)?;
    let undo = |e: String| {
        drop_mode(conn, output, mode);
        e
    };
    conn.randr_add_output_mode(output, mode)
        .map_err(err)?
        .check()
        .map_err(|e| undo(err(e)))?;
    let before = screen_size(conn, snap.root)?;
    if need.0 > before.0 || need.1 > before.1 {
        resize(conn, snap, (need.0.max(before.0), need.1.max(before.1))).map_err(undo)?;
    }
    if let Err(e) = set_crtc(conn, snap, crtc, (x as i16, 0), mode, &[output]) {
        let _ = resize(conn, snap, before);
        return Err(undo(e));
    }
    Ok(())
}

fn resize_spare(
    conn: &Conn,
    snap: &Snapshot,
    name: &str,
    output: u32,
    crtc: u32,
    w: u32,
    h: u32,
) -> Result<(), String> {
    let Some(info) = snap.crtc(crtc) else {
        return Err("That display is not available.".into());
    };
    if (u32::from(info.width), u32::from(info.height)) == (w, h) {
        return Ok(());
    }
    let old = info.mode;
    let need = snap.needed(
        Some(crtc),
        Some((i32::from(info.x), i32::from(info.y), w, h)),
    );
    if need.0 > snap.largest.0 || need.1 > snap.largest.1 {
        return Err(format!(
            "The X screen cannot grow to {}x{} (largest {}x{}).",
            need.0, need.1, snap.largest.0, snap.largest.1
        ));
    }
    let mode = make_mode(conn, snap, &spare_mode_name(name, w, h), w, h)?;
    conn.randr_add_output_mode(output, mode)
        .map_err(err)?
        .check()
        .map_err(err)?;
    let before = screen_size(conn, snap.root)?;
    if need.0 > before.0 || need.1 > before.1 {
        resize(conn, snap, (need.0.max(before.0), need.1.max(before.1)))?;
    }
    if let Err(e) = set_crtc(conn, snap, crtc, (info.x, info.y), mode, &[output]) {
        drop_mode(conn, output, mode);
        let _ = resize(conn, snap, before);
        return Err(e);
    }
    drop_mode(conn, output, old);
    if need != screen_size(conn, snap.root)? {
        resize(conn, snap, need)?;
    }
    Ok(())
}

/// Gives a widened output the virtual `parts`, left to right after its original part; with
/// none, puts the output back to its original mode and removes the monitors.
fn set_wide(
    conn: &Conn,
    snap: &Snapshot,
    wide: &Wide,
    names: &[String],
    parts: &[(String, (u32, u32), i16)],
) -> Result<(), String> {
    let root = snap.root;
    let main = main_monitor_name();
    if parts.is_empty() {
        for n in names {
            delete_monitor(conn, root, n);
        }
        delete_monitor(conn, root, &main);
        if wide.mode != wide.original {
            set_crtc(conn, snap, wide.crtc, (0, 0), wide.original, &[wide.output])?;
            drop_mode(conn, wide.output, wide.mode);
        }
        return resize(conn, snap, wide.original_size);
    }
    let sizes: Vec<(u32, u32)> = parts.iter().map(|p| p.1).collect();
    let (lefts, whole) = wide_layout(wide.original_size, &sizes);
    if whole.0 > snap.largest.0 || whole.1 > snap.largest.1 || whole.0 > i16::MAX as u32 {
        return Err(format!(
            "The X screen cannot grow to {}x{} (largest {}x{}).",
            whole.0, whole.1, snap.largest.0, snap.largest.1
        ));
    }
    let mode_name = wide_mode_name(wide.original, whole.0, whole.1);
    let mode = make_mode(conn, snap, &mode_name, whole.0, whole.1)?;
    if mode != wide.mode {
        conn.randr_add_output_mode(wide.output, mode)
            .map_err(err)?
            .check()
            .map_err(err)?;
        let before = screen_size(conn, root)?;
        if whole.0 > before.0 || whole.1 > before.1 {
            resize(conn, snap, (whole.0.max(before.0), whole.1.max(before.1)))?;
        }
        if let Err(e) = set_crtc(conn, snap, wide.crtc, (0, 0), mode, &[wide.output]) {
            drop_mode(conn, wide.output, mode);
            let _ = resize(conn, snap, before);
            return Err(e);
        }
        if wide.mode != wide.original {
            drop_mode(conn, wide.output, wide.mode);
        }
        if whole != screen_size(conn, root)? {
            resize(conn, snap, whole)?;
        }
    }
    let (ow, oh) = wide.original_size;
    set_monitor(conn, root, &main, (0, 0, ow, oh), vec![wide.output], true)?;
    for ((name, (w, h), _), x) in parts.iter().zip(lefts) {
        set_monitor(conn, root, name, (x, 0, *w, *h), Vec::new(), false)?;
    }
    for n in names {
        if !parts.iter().any(|p| &p.0 == n) {
            delete_monitor(conn, root, n);
        }
    }
    Ok(())
}

/// One part of a widened output: its name (empty for the original part) and place.
pub(crate) type WidePart = (String, i32, i32, u32, u32);

/// The output list of a widened output: the original part keeps the output's name and id, each
/// virtual part is an output named after its monitor. `None` when no output is widened.
pub(crate) fn wide_outputs(conn: &impl Connection, root: u32) -> Option<(u32, Vec<WidePart>)> {
    let monitors = conn.randr_get_monitors(root, false).ok()?.reply().ok()?;
    let main = main_monitor_name();
    let mut named = Vec::new();
    for m in monitors.monitors {
        let name = conn
            .get_atom_name(m.name)
            .ok()?
            .reply()
            .map(|r| String::from_utf8_lossy(&r.name).into_owned())
            .ok()?;
        named.push((name, m));
    }
    let (_, main_info) = named
        .iter()
        .find(|(n, m)| *n == main && m.outputs.len() == 1)?;
    let output = main_info.outputs[0];
    let mut list = vec![(
        String::new(),
        i32::from(main_info.x),
        i32::from(main_info.y),
        u32::from(main_info.width),
        u32::from(main_info.height),
    )];
    let prefix = format!("{} ", polter_brand::APP_NAME);
    for (n, m) in &named {
        if m.outputs.is_empty() && n.starts_with(&prefix) && *n != main {
            list.push((
                n.clone(),
                i32::from(m.x),
                i32::from(m.y),
                u32::from(m.width),
                u32::from(m.height),
            ));
        }
    }
    Some((output, list))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spare_mode_names_round_trip() {
        let name = spare_mode_name("Polter Display", 1080, 2400);
        assert_eq!(name, "Polter Display 1080x2400");
        assert!(is_spare_mode(&name, "Polter Display"));
        assert!(!is_spare_mode(&name, "Polter Window Room"));
        assert!(!is_spare_mode("Polter Display", "Polter Display"));
        assert!(!is_spare_mode("Polter Displayx 1x1", "Polter Display"));
        assert!(!is_spare_mode("1920x1080", "Polter Display"));
    }

    #[test]
    fn wide_mode_names_keep_the_original_mode() {
        let name = wide_mode_name(0x3a, 2560, 720);
        assert_eq!(wide_original(&name), Some(0x3a));
        assert_eq!(wide_original("1920x1080"), None);
        assert_eq!(wide_original("Polter Wide zz 1x1"), None);
        assert_eq!(wide_original("Polter Wide 3a"), None);
    }

    #[test]
    fn only_frameless_outputs_are_widened() {
        assert!(frameless_output("screen"));
        assert!(frameless_output("VNC-0"));
        assert!(!frameless_output("eDP-1"));
        assert!(!frameless_output("Virtual-1"));
    }

    #[test]
    fn modes_run_at_sixty_hertz() {
        let m = mode_info(1280, 720);
        assert_eq!((m.width, m.height), (1280, 720));
        assert!(m.htotal > m.hsync_end && m.hsync_end > m.hsync_start && m.hsync_start > m.width);
        assert!(m.vtotal > m.vsync_end && m.vsync_end > m.vsync_start && m.vsync_start > m.height);
        assert_eq!(crate::x11::refresh_mhz(&m), 60_000);
    }

    #[test]
    fn wide_parts_follow_the_original() {
        let (lefts, whole) = wide_layout((1280, 720), &[(400, 900), (300, 300)]);
        assert_eq!(lefts, vec![1280, 1680]);
        assert_eq!(whole, (1980, 900));
        let (lefts, whole) = wide_layout((1280, 720), &[]);
        assert!(lefts.is_empty());
        assert_eq!(whole, (1280, 720));
    }
}
