//! Wayland detection and the output list from wl_output and xdg-output.

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

use crate::{non_wlr_wayland, output_id, Desktop, ModeList, Output, OutputMode};

const SCREENCOPY: &str = "zwlr_screencopy_manager_v1";

pub(crate) fn detect() -> Desktop {
    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            return Desktop::Unsupported(format!(
                "Cannot connect to the Wayland compositor (WAYLAND_DISPLAY={}): {e}",
                std::env::var("WAYLAND_DISPLAY").unwrap_or_default()
            ))
        }
    };
    let globals = match registry_queue_init::<State>(&conn) {
        Ok((g, _)) => g,
        Err(e) => return Desktop::Unsupported(format!("Wayland registry: {e}")),
    };
    let has = globals
        .contents()
        .with_list(|list| list.iter().any(|g| g.interface == SCREENCOPY));
    if has {
        Desktop::Wlroots
    } else {
        non_wlr_wayland()
    }
}

#[derive(Default)]
struct Head {
    name: Option<String>,
    mode: Option<(i32, i32, i32)>,
    /// Every advertised mode: width, height, refresh, current, preferred.
    modes: Vec<(i32, i32, i32, bool, bool)>,
    transform: Option<wl_output::Transform>,
    scale: i32,
    geometry_pos: (i32, i32),
    logical_pos: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
}

#[derive(Default)]
struct State {
    heads: Vec<Head>,
}

fn rotated(h: &Head) -> bool {
    matches!(
        h.transform,
        Some(
            wl_output::Transform::_90
                | wl_output::Transform::_270
                | wl_output::Transform::Flipped90
                | wl_output::Transform::Flipped270
        )
    )
}

fn head_name(h: &Head) -> String {
    h.name.clone().unwrap_or_else(|| "WL-1".into())
}

pub(crate) fn mode_list(id: u32) -> Result<ModeList, String> {
    // Output management lists every mode and can switch them.
    if let Some(list) = crate::wlr_modes::mode_list(id) {
        return Ok(list);
    }
    let heads = heads()?;
    let head = heads
        .iter()
        .find(|h| output_id(&head_name(h)) == id)
        .ok_or("That display is not available.")?;
    let modes = head
        .modes
        .iter()
        .enumerate()
        .map(|(i, &(w, h, r, current, preferred))| OutputMode {
            id: i as u32,
            width: u32::try_from(w).unwrap_or(0),
            height: u32::try_from(h).unwrap_or(0),
            refresh_mhz: u32::try_from(r).unwrap_or(0),
            current,
            preferred,
        })
        .collect();
    Ok(ModeList {
        modes,
        quarter_turn: rotated(head),
        can_switch: false,
    })
}

pub(crate) fn outputs() -> Result<Vec<Output>, String> {
    let heads = heads()?;
    let list = heads
        .iter()
        .filter_map(|h| {
            let (mw, mh, refresh) = h.mode?;
            let (pw, ph) = if rotated(h) { (mh, mw) } else { (mw, mh) };
            let scale = h.scale.max(1);
            let (lw, lh) = h.logical_size.unwrap_or((pw / scale, ph / scale));
            let (x, y) = h.logical_pos.unwrap_or(h.geometry_pos);
            let name = head_name(h);
            Some(Output {
                id: output_id(&name),
                name,
                x,
                y,
                width: u32::try_from(lw).unwrap_or(0),
                height: u32::try_from(lh).unwrap_or(0),
                pixel_width: u32::try_from(pw).unwrap_or(0),
                pixel_height: u32::try_from(ph).unwrap_or(0),
                refresh_mhz: u32::try_from(refresh).unwrap_or(0),
                primary: false,
            })
        })
        .filter(|o| o.pixel_width > 0 && o.pixel_height > 0)
        .collect();
    Ok(list)
}

/// Every wl_output with its modes and, when available, its xdg-output geometry.
fn heads() -> Result<Vec<Head>, String> {
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("Cannot connect to the Wayland compositor: {e}"))?;
    let (globals, mut queue) =
        registry_queue_init::<State>(&conn).map_err(|e| format!("Wayland registry: {e}"))?;
    let qh = queue.handle();
    let mut state = State::default();
    let mut proxies = Vec::new();
    let manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1> =
        globals.bind(&qh, 1..=3, ()).ok();
    globals.contents().with_list(|list| {
        for g in list.iter().filter(|g| g.interface == "wl_output") {
            let index = state.heads.len();
            state.heads.push(Head {
                scale: 1,
                ..Head::default()
            });
            let out: wl_output::WlOutput =
                globals
                    .registry()
                    .bind(g.name, g.version.min(4), &qh, index);
            if let Some(m) = &manager {
                proxies.push(m.get_xdg_output(&out, &qh, index));
            }
            drop(out);
        }
    });
    // The first round trip delivers the output events, the second the xdg-output ones.
    for _ in 0..2 {
        queue
            .roundtrip(&mut state)
            .map_err(|e| format!("Wayland: {e}"))?;
    }
    for p in proxies {
        p.destroy();
    }
    Ok(state.heads)
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(head) = state.heads.get_mut(*index) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                x, y, transform, ..
            } => {
                head.geometry_pos = (x, y);
                if let WEnum::Value(t) = transform {
                    head.transform = Some(t);
                }
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                let current = match flags {
                    WEnum::Value(f) => f.contains(wl_output::Mode::Current),
                    WEnum::Unknown(bits) => bits & 1 != 0,
                };
                let preferred = match flags {
                    WEnum::Value(f) => f.contains(wl_output::Mode::Preferred),
                    WEnum::Unknown(bits) => bits & 2 != 0,
                };
                if current {
                    head.mode = Some((width, height, refresh));
                    for m in &mut head.modes {
                        m.3 = false;
                    }
                }
                match head
                    .modes
                    .iter_mut()
                    .find(|m| (m.0, m.1, m.2) == (width, height, refresh))
                {
                    Some(m) => {
                        m.3 |= current;
                        m.4 |= preferred;
                    }
                    None => head
                        .modes
                        .push((width, height, refresh, current, preferred)),
                }
            }
            wl_output::Event::Scale { factor } => head.scale = factor,
            wl_output::Event::Name { name } if head.name.is_none() => head.name = Some(name),
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &zxdg_output_manager_v1::ZxdgOutputManagerV1,
        _: zxdg_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        proxy: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(head) = state.heads.get_mut(*index) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => head.logical_pos = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                head.logical_size = Some((width, height))
            }
            // wl_output.name (version 4) wins; xdg-output names come from version 2 on.
            zxdg_output_v1::Event::Name { name } if proxy.version() >= 2 && head.name.is_none() => {
                head.name = Some(name)
            }
            _ => {}
        }
    }
}
