//! OS-neutral half of the Windows mode list: numbering the `(width, height, hz)` modes of a
//! display and marking the current one, and finding a mode again by its id. Built on Linux too,
//! so the tests run without Windows.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use crate::OutputMode;

/// The modes given as `(width, height, hz)` in pixels as shown. Ids are list positions plus one
/// (0 stays free for a current mode the list lacks). The current mode is the one of the
/// display's pixel size whose rate is closest to `refresh_mhz`.
pub(crate) fn numbered(
    modes: &[(u32, u32, u32)],
    pixel_width: u32,
    pixel_height: u32,
    refresh_mhz: u32,
) -> Vec<OutputMode> {
    let current = modes
        .iter()
        .enumerate()
        .filter(|(_, m)| m.0 == pixel_width && m.1 == pixel_height)
        .min_by_key(|(_, m)| (u64::from(m.2) * 1000).abs_diff(u64::from(refresh_mhz)))
        .map(|(i, _)| i);
    modes
        .iter()
        .enumerate()
        .map(|(i, &(width, height, hz))| OutputMode {
            id: i as u32 + 1,
            width,
            height,
            refresh_mhz: hz.saturating_mul(1000),
            current: Some(i) == current,
            preferred: false,
        })
        .collect()
}

/// The position in `modes` of mode id `mode_id`, if there is such a mode.
pub(crate) fn position(modes: &[(u32, u32, u32)], mode_id: u32) -> Option<usize> {
    let i = (mode_id as usize).checked_sub(1)?;
    (i < modes.len()).then_some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_current_mode() {
        let modes = [(2560, 1440, 144), (2560, 1440, 60), (1920, 1080, 60)];
        let list = numbered(&modes, 2560, 1440, 59_951);
        let ids: Vec<u32> = list.iter().map(|m| m.id).collect();
        assert_eq!(ids, [1, 2, 3]);
        let current: Vec<u32> = list.iter().filter(|m| m.current).map(|m| m.id).collect();
        assert_eq!(current, [2]);
        assert_eq!(list[0].refresh_mhz, 144_000);
        assert!(numbered(&modes, 1280, 720, 60_000)
            .iter()
            .all(|m| !m.current));
        assert!(numbered(&[], 1280, 720, 60_000).is_empty());
    }

    #[test]
    fn positions() {
        let modes = [(1920, 1080, 60), (1280, 720, 60)];
        assert_eq!(position(&modes, 1), Some(0));
        assert_eq!(position(&modes, 2), Some(1));
        assert_eq!(position(&modes, 0), None);
        assert_eq!(position(&modes, 3), None);
    }
}
