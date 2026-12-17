//! Windows displays through `polter-win-media`: the active displays (ids hash the monitor
//! device path, as in every Windows crate), their modes as shown (rotation applied, so never a
//! quarter turn) and a dynamic mode switch that the driver tests first and the registry never
//! keeps.

use polter_win_media::display as wd;

use crate::win_modes::{numbered, position};
use crate::{ModeList, Output};

fn plain(modes: &[wd::Mode]) -> Vec<(u32, u32, u32)> {
    modes.iter().map(|m| (m.width, m.height, m.hz)).collect()
}

/// The active displays, primary first.
pub(crate) fn outputs() -> Result<Vec<Output>, String> {
    Ok(wd::displays()?
        .into_iter()
        .map(|d| Output {
            id: d.id,
            name: d.name,
            x: d.x,
            y: d.y,
            width: d.width,
            height: d.height,
            pixel_width: d.pixel_width,
            pixel_height: d.pixel_height,
            refresh_mhz: d.refresh_mhz,
            primary: d.primary,
        })
        .collect())
}

/// The modes of display `id`.
pub(crate) fn mode_list(id: u32) -> Result<ModeList, String> {
    let d = wd::display(id).ok_or_else(|| "That display is not connected.".to_string())?;
    let modes = wd::modes(id)?;
    Ok(ModeList {
        modes: numbered(&plain(&modes), d.pixel_width, d.pixel_height, d.refresh_mhz),
        quarter_turn: false,
        can_switch: true,
    })
}

/// Switches display `id` to mode `mode_id` of [`mode_list`].
pub(crate) fn set_mode(id: u32, mode_id: u32) -> Result<(), String> {
    let modes = wd::modes(id)?;
    let i = position(&plain(&modes), mode_id)
        .ok_or_else(|| "That display mode is no longer offered.".to_string())?;
    wd::set_mode(id, modes[i])
}
