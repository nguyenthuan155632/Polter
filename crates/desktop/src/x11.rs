//! X11 detection and the RandR output list.

use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _, ModeFlag};
use x11rb::protocol::xproto::ConnectionExt as _;

use crate::{output_id, Desktop, ModeList, Output, OutputMode};

/// One connection kept open for the life of the process. An X server with no clients left
/// resets and refuses connections for a moment (Xvfb without a window manager does), which
/// would make the next connection of any part of the host fail.
static KEEP_ALIVE: std::sync::OnceLock<x11rb::rust_connection::RustConnection> =
    std::sync::OnceLock::new();

pub(crate) fn detect() -> Desktop {
    if KEEP_ALIVE.get().is_some() {
        return Desktop::X11;
    }
    let mut attempt = x11rb::connect(None);
    for _ in 0..10 {
        if attempt.is_ok() {
            break;
        }
        // The server may be resetting after its last client left.
        std::thread::sleep(std::time::Duration::from_millis(100));
        attempt = x11rb::connect(None);
    }
    match attempt {
        Ok((conn, _)) => {
            let _ = KEEP_ALIVE.set(conn);
            Desktop::X11
        }
        Err(e) => Desktop::Unsupported(format!(
            "Cannot connect to the X server on DISPLAY={}: {e}",
            std::env::var("DISPLAY").unwrap_or_default()
        )),
    }
}

pub(crate) fn outputs() -> Result<Vec<Output>, String> {
    let (conn, screen_num) =
        x11rb::connect(None).map_err(|e| format!("Cannot connect to the X server: {e}"))?;
    outputs_on(&conn, screen_num)
}

/// The outputs of screen `screen_num` of an open connection.
pub(crate) fn outputs_on(conn: &impl Connection, screen_num: usize) -> Result<Vec<Output>, String> {
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or("The X server reported no screen")?;
    let whole = Output {
        id: output_id("screen"),
        name: "screen".into(),
        x: 0,
        y: 0,
        width: u32::from(screen.width_in_pixels),
        height: u32::from(screen.height_in_pixels),
        pixel_width: u32::from(screen.width_in_pixels),
        pixel_height: u32::from(screen.height_in_pixels),
        refresh_mhz: 0,
        primary: true,
    };
    match randr_outputs(conn, screen.root) {
        Ok(list) if !list.is_empty() => Ok(split_widened(conn, screen.root, list)),
        // No RandR 1.3 or no active CRTC: the root window is the only screen.
        _ => Ok(vec![whole]),
    }
}

fn randr_outputs(conn: &impl Connection, root: u32) -> Result<Vec<Output>, String> {
    let err = |e: &dyn std::fmt::Display| format!("RandR: {e}");
    if conn
        .extension_information(randr::X11_EXTENSION_NAME)
        .map_err(|e| err(&e))?
        .is_none()
    {
        return Ok(Vec::new());
    }
    let version = conn
        .randr_query_version(1, 5)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?;
    if (version.major_version, version.minor_version) < (1, 3) {
        return Ok(Vec::new());
    }
    let res = conn
        .randr_get_screen_resources_current(root)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?;
    let primary = conn
        .randr_get_output_primary(root)
        .map_err(|e| err(&e))?
        .reply()
        .map(|r| r.output)
        .unwrap_or(0);
    let mut list = Vec::new();
    for &output in &res.outputs {
        let Ok(info) = conn
            .randr_get_output_info(output, res.config_timestamp)
            .map_err(|e| err(&e))?
            .reply()
        else {
            continue;
        };
        // A disconnected output that shows a picture is a virtual display.
        if info.crtc == 0 {
            continue;
        }
        let Ok(crtc) = conn
            .randr_get_crtc_info(info.crtc, res.config_timestamp)
            .map_err(|e| err(&e))?
            .reply()
        else {
            continue;
        };
        if crtc.width == 0 || crtc.height == 0 || crtc.mode == 0 {
            continue;
        }
        let refresh_mhz = res
            .modes
            .iter()
            .find(|m| m.id == crtc.mode)
            .map(refresh_mhz)
            .unwrap_or(0);
        let name = String::from_utf8_lossy(&info.name).into_owned();
        list.push(Output {
            id: output_id(&name),
            name,
            x: i32::from(crtc.x),
            y: i32::from(crtc.y),
            width: u32::from(crtc.width),
            height: u32::from(crtc.height),
            pixel_width: u32::from(crtc.width),
            pixel_height: u32::from(crtc.height),
            refresh_mhz,
            primary: output == primary,
        });
    }
    Ok(list)
}

/// The list with a widened output cut into its original part and its virtual displays.
fn split_widened(conn: &impl Connection, root: u32, mut list: Vec<Output>) -> Vec<Output> {
    let Some((output, parts)) = crate::x11_virtual::wide_outputs(conn, root) else {
        return list;
    };
    let name = conn
        .randr_get_output_info(output, x11rb::CURRENT_TIME)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|i| String::from_utf8_lossy(&i.name).into_owned());
    let Some(index) = name.and_then(|n| list.iter().position(|o| o.name == n)) else {
        return list;
    };
    let whole = list[index].clone();
    for (i, (name, x, y, w, h)) in parts.into_iter().enumerate() {
        let mut part = whole.clone();
        (part.x, part.y, part.width, part.height) = (x, y, w, h);
        (part.pixel_width, part.pixel_height) = (w, h);
        if i == 0 {
            list[index] = part;
        } else {
            part.id = output_id(&name);
            part.name = name;
            part.primary = false;
            list.push(part);
        }
    }
    list
}

/// Refresh rate of a RandR mode in millihertz.
pub(crate) fn refresh_mhz(mode: &randr::ModeInfo) -> u32 {
    let mut vtotal = u64::from(mode.vtotal);
    if mode.mode_flags.contains(ModeFlag::DOUBLE_SCAN) {
        vtotal *= 2;
    }
    if mode.mode_flags.contains(ModeFlag::INTERLACE) {
        vtotal /= 2;
    }
    let total = u64::from(mode.htotal) * vtotal;
    if total == 0 {
        return 0;
    }
    u32::try_from(u64::from(mode.dot_clock) * 1000 / total).unwrap_or(0)
}

/// RandR state of one output found by id.
struct Found {
    root: u32,
    output: u32,
    res: randr::GetScreenResourcesCurrentReply,
    info: randr::GetOutputInfoReply,
    crtc: randr::GetCrtcInfoReply,
}

fn find(conn: &impl Connection, root: u32, id: u32) -> Result<Found, String> {
    let err = |e: &dyn std::fmt::Display| format!("RandR: {e}");
    let res = conn
        .randr_get_screen_resources_current(root)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?;
    for &output in &res.outputs {
        let info = conn
            .randr_get_output_info(output, res.config_timestamp)
            .map_err(|e| err(&e))?
            .reply()
            .map_err(|e| err(&e))?;
        if output_id(&String::from_utf8_lossy(&info.name)) != id || info.crtc == 0 {
            continue;
        }
        let crtc = conn
            .randr_get_crtc_info(info.crtc, res.config_timestamp)
            .map_err(|e| err(&e))?
            .reply()
            .map_err(|e| err(&e))?;
        return Ok(Found {
            root,
            output,
            res,
            info,
            crtc,
        });
    }
    Err("That display is not available.".into())
}

fn connect() -> Result<(x11rb::rust_connection::RustConnection, u32), String> {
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

fn quarter_turn(rotation: randr::Rotation) -> bool {
    rotation.contains(randr::Rotation::ROTATE90) || rotation.contains(randr::Rotation::ROTATE270)
}

pub(crate) fn mode_list(id: u32) -> Result<ModeList, String> {
    let (conn, root) = connect()?;
    let found = match find(&conn, root, id) {
        Ok(f) => f,
        // No RandR output: the root window is the only mode.
        Err(_) if id == output_id("screen") => {
            let screen = &conn.setup().roots[0];
            return Ok(ModeList {
                modes: vec![OutputMode {
                    id: 0,
                    width: u32::from(screen.width_in_pixels),
                    height: u32::from(screen.height_in_pixels),
                    refresh_mhz: 0,
                    current: true,
                    preferred: true,
                }],
                quarter_turn: false,
                can_switch: false,
            });
        }
        Err(e) => return Err(e),
    };
    if let Some((output, parts)) = crate::x11_virtual::wide_outputs(&conn, root) {
        if let Some(&(_, _, _, w, h)) = parts.first().filter(|_| output == found.output) {
            // The widened output: only its original part is shown, and it keeps its mode.
            let refresh = found
                .res
                .modes
                .iter()
                .find(|m| m.id == found.crtc.mode)
                .map(refresh_mhz)
                .unwrap_or(0);
            return Ok(ModeList {
                modes: vec![OutputMode {
                    id: found.crtc.mode,
                    width: w,
                    height: h,
                    refresh_mhz: refresh,
                    current: true,
                    preferred: true,
                }],
                quarter_turn: false,
                can_switch: false,
            });
        }
    }
    let preferred = usize::from(found.info.num_preferred);
    let modes = found
        .info
        .modes
        .iter()
        .enumerate()
        .filter_map(|(i, &m)| {
            let info = found.res.modes.iter().find(|x| x.id == m)?;
            Some(OutputMode {
                id: m,
                width: u32::from(info.width),
                height: u32::from(info.height),
                refresh_mhz: refresh_mhz(info),
                current: m == found.crtc.mode,
                preferred: i < preferred,
            })
        })
        .collect();
    Ok(ModeList {
        modes,
        quarter_turn: quarter_turn(found.crtc.rotation),
        can_switch: true,
    })
}

pub(crate) fn set_mode(id: u32, mode_id: u32) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| format!("RandR: {e}");
    let (conn, root) = connect()?;
    let f = find(&conn, root, id)?;
    if !f.info.modes.contains(&mode_id) {
        return Err("The display does not offer that mode.".into());
    }
    let mode = f
        .res
        .modes
        .iter()
        .find(|m| m.id == mode_id)
        .ok_or("The display does not offer that mode.")?;
    let (mut w, mut h) = (u32::from(mode.width), u32::from(mode.height));
    if quarter_turn(f.crtc.rotation) {
        std::mem::swap(&mut w, &mut h);
    }
    // The screen must hold every active CRTC, with this one at its new size.
    let (mut need_w, mut need_h) = (0u32, 0u32);
    for &c in &f.res.crtcs {
        let (x, y, cw, ch) = if c == f.info.crtc {
            (f.crtc.x, f.crtc.y, w, h)
        } else {
            let Ok(ci) = conn
                .randr_get_crtc_info(c, f.res.config_timestamp)
                .map_err(|e| err(&e))?
                .reply()
            else {
                continue;
            };
            if ci.mode == 0 {
                continue;
            }
            (ci.x, ci.y, u32::from(ci.width), u32::from(ci.height))
        };
        need_w = need_w.max(u32::try_from(i32::from(x)).unwrap_or(0) + cw);
        need_h = need_h.max(u32::try_from(i32::from(y)).unwrap_or(0) + ch);
    }
    let range = conn
        .randr_get_screen_size_range(f.root)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?;
    if need_w > u32::from(range.max_width) || need_h > u32::from(range.max_height) {
        return Err(format!(
            "The X screen cannot grow to {need_w}x{need_h} (largest {}x{}).",
            range.max_width, range.max_height
        ));
    }
    let geometry = conn
        .get_geometry(f.root)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?;
    let (cur_w, cur_h) = (u32::from(geometry.width), u32::from(geometry.height));
    let screen = &conn.setup().roots[0];
    let mm = |px: u32, cur_px: u32, cur_mm: u16| -> u32 {
        if cur_mm == 0 || cur_px == 0 {
            px * 254 / 960
        } else {
            px * u32::from(cur_mm) / cur_px
        }
    };
    let resize = |sw: u32, sh: u32| -> Result<(), String> {
        conn.randr_set_screen_size(
            f.root,
            sw as u16,
            sh as u16,
            mm(sw, cur_w, screen.width_in_millimeters),
            mm(sh, cur_h, screen.height_in_millimeters),
        )
        .map_err(|e| err(&e))?
        .check()
        .map_err(|e| err(&e))
    };
    if need_w > cur_w || need_h > cur_h {
        resize(need_w.max(cur_w), need_h.max(cur_h))?;
    }
    let reply = conn
        .randr_set_crtc_config(
            f.info.crtc,
            x11rb::CURRENT_TIME,
            f.res.config_timestamp,
            f.crtc.x,
            f.crtc.y,
            mode_id,
            f.crtc.rotation,
            &f.crtc.outputs,
        )
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?;
    if reply.status != randr::SetConfig::SUCCESS {
        return Err(format!(
            "The X server refused the mode ({:?}).",
            reply.status
        ));
    }
    if need_w < cur_w || need_h < cur_h {
        resize(need_w, need_h)?;
    }
    conn.flush().map_err(|e| err(&e))?;
    Ok(())
}
