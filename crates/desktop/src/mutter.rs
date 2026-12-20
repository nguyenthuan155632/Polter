//! Display modes and virtual displays on GNOME (Wayland), through Mutter's own D-Bus interfaces
//! (`polter_portal::mutter`): `DisplayConfig` lists and switches modes (as a temporary
//! configuration, which the host puts back when the viewer leaves), and `RecordVirtual` makes
//! virtual monitors of any size, without a question at the computer. A virtual monitor lives as
//! long as this process holds it; GNOME removes it when the process ends.

use std::sync::{Arc, Mutex, MutexGuard};

use polter_portal::mutter::{self, VirtualMonitor};

use crate::{output_id, ModeList, OutputMode, VirtualSlot};

/// Largest side of a virtual display in pixels.
const LARGEST_SIDE: u32 = 8192;

/// The virtual monitors made here, one per slot.
static SLOTS: Mutex<[Option<Arc<VirtualMonitor>>; 2]> = Mutex::new([None, None]);

fn slots() -> MutexGuard<'static, [Option<Arc<VirtualMonitor>>; 2]> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

fn index(slot: VirtualSlot) -> usize {
    match slot {
        VirtualSlot::Display => 0,
        VirtualSlot::Room => 1,
    }
}

/// The monitor with output id `id`, its current state, and its logical monitor's transform.
fn find(id: u32) -> Result<(mutter::DisplayState, String), String> {
    let state = mutter::display_state().map_err(|e| e.to_string())?;
    let connector = state
        .monitors
        .iter()
        .find(|m| output_id(&m.connector) == id)
        .map(|m| m.connector.clone())
        .ok_or("That display is not available.")?;
    Ok((state, connector))
}

/// Modes of output `id` as Mutter lists them; ids are list positions.
pub(crate) fn mode_list(id: u32) -> Result<ModeList, String> {
    let (state, connector) = find(id)?;
    let monitor = state
        .monitor(&connector)
        .ok_or("That display is not available.")?;
    Ok(ModeList {
        modes: to_modes(&monitor.modes),
        quarter_turn: state
            .logical_of(&connector)
            .is_some_and(mutter::LogicalMonitor::quarter_turn),
        can_switch: true,
    })
}

fn to_modes(modes: &[mutter::MonitorMode]) -> Vec<OutputMode> {
    modes
        .iter()
        .enumerate()
        .map(|(i, m)| OutputMode {
            id: i as u32,
            width: u32::try_from(m.width).unwrap_or(0),
            height: u32::try_from(m.height).unwrap_or(0),
            refresh_mhz: (m.refresh * 1000.0).round() as u32,
            current: m.current,
            preferred: m.preferred,
        })
        .collect()
}

/// Switches output `id` to mode `mode_id` of [`mode_list`].
pub(crate) fn set_mode(id: u32, mode_id: u32) -> Result<(), String> {
    let (state, connector) = find(id)?;
    let monitor = state
        .monitor(&connector)
        .ok_or("That display is not available.")?;
    let mode = monitor
        .modes
        .get(mode_id as usize)
        .ok_or("The display does not offer that mode.")?;
    let config =
        mutter::config_with(&state, &connector, &mode.id, None).map_err(|e| e.to_string())?;
    mutter::apply(state.serial, &config).map_err(|e| e.to_string())
}

/// Whether GNOME can make virtual monitors here; asked once.
pub(crate) fn offered() -> bool {
    static OFFERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFFERED.get_or_init(mutter::virtual_available)
}

/// Output id of the virtual monitor of `slot`, while it exists.
pub(crate) fn find_virtual(slot: VirtualSlot) -> Option<u32> {
    let mut slots = slots();
    let entry = &mut slots[index(slot)];
    if entry.as_ref().is_some_and(|m| m.is_closed()) {
        *entry = None;
    }
    entry.as_ref().map(|m| output_id(m.connector()))
}

/// Makes the virtual monitor of `slot`, or resizes it, at `width` x `height` logical pixels
/// (twice the pixels at scale 2 with `hidpi`); its output id.
pub(crate) fn add(slot: VirtualSlot, width: u32, height: u32, hidpi: bool) -> Result<u32, String> {
    let factor = if hidpi { 2 } else { 1 };
    let (pw, ph) = (width.saturating_mul(factor), height.saturating_mul(factor));
    if !(1..=LARGEST_SIDE).contains(&pw) || !(1..=LARGEST_SIDE).contains(&ph) {
        return Err(format!(
            "Display dimensions must be between 1 and {LARGEST_SIDE} pixels per side."
        ));
    }
    let mut slots = slots();
    let entry = &mut slots[index(slot)];
    if entry.as_ref().is_some_and(|m| m.is_closed()) {
        *entry = None;
    }
    let monitor = match entry.take() {
        Some(m) if m.size() == (pw, ph) || m.resize(pw, ph) => m,
        Some(m) => {
            // GNOME did not take the new size: make the monitor again.
            m.close();
            VirtualMonitor::open(pw, ph).map_err(|e| e.to_string())?
        }
        None => VirtualMonitor::open(pw, ph).map_err(|e| e.to_string())?,
    };
    let connector = monitor.connector().to_string();
    *entry = Some(monitor);
    drop(slots);
    set_scale(&connector, f64::from(factor))?;
    Ok(output_id(&connector))
}

/// Gives the monitor on `connector` scale `scale` if it has another one and its mode offers it.
fn set_scale(connector: &str, scale: f64) -> Result<(), String> {
    let state = mutter::display_state().map_err(|e| e.to_string())?;
    let Some(logical) = state.logical_of(connector) else {
        return Ok(());
    };
    let Some(mode) = state.monitor(connector).and_then(mutter::Monitor::current) else {
        return Ok(());
    };
    let offered = mode.scales.iter().any(|s| (s - scale).abs() < 1e-3);
    if (logical.scale - scale).abs() < 1e-3 || !offered {
        return Ok(());
    }
    let config = mutter::config_with(&state, connector, &mode.id, Some(scale))?;
    mutter::apply(state.serial, &config).map_err(|e| e.to_string())
}

/// Removes the virtual monitor of `slot`; nothing to do when there is none.
pub(crate) fn remove(slot: VirtualSlot) -> Result<(), String> {
    if let Some(m) = slots()[index(slot)].take() {
        m.close();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_keep_mutter_order_and_flags() {
        let m = |id: &str, w, h, r, current| mutter::MonitorMode {
            id: id.into(),
            width: w,
            height: h,
            refresh: r,
            preferred_scale: 1.0,
            scales: vec![1.0],
            current,
            preferred: !current,
        };
        let list = to_modes(&[
            m("2560x1440@59.951", 2560, 1440, 59.951, false),
            m("1920x1080@60.000", 1920, 1080, 60.0, true),
        ]);
        assert_eq!(list[0].id, 0);
        assert_eq!(list[0].refresh_mhz, 59_951);
        assert!(list[0].preferred && !list[0].current);
        assert_eq!(
            (list[1].id, list[1].width, list[1].current),
            (1, 1920, true)
        );
    }
}
