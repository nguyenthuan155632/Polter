//! Display mode snapshots, mode listing, "match screen" selection and mode switching.

use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString};
use objc2_core_graphics::{
    kCGDisplayShowDuplicateLowResolutionModes, CGBeginDisplayConfiguration,
    CGCancelDisplayConfiguration, CGCompleteDisplayConfiguration,
    CGConfigureDisplayWithDisplayMode, CGConfigureOption, CGDisplayBounds, CGDisplayConfigRef,
    CGDisplayCopyAllDisplayModes, CGDisplayMode, CGError,
};

use crate::cg::CGDirectDisplayID;
use crate::PlatformError;

/// Snapshot of a display mode, as saved in the settings file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlatformDisplayMode {
    /// IOKit display mode id.
    pub id: i32,
    /// Width in points.
    pub width: i64,
    /// Height in points.
    pub height: i64,
    /// Width in pixels.
    pub pixel_width: i64,
    /// Height in pixels.
    pub pixel_height: i64,
    /// Refresh rate in Hz, 0 when unspecified.
    pub refresh_rate: f64,
}

/// Mode picked by [`PlatformDisplayMode::matching_choice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeChoice {
    /// The current mode already fits.
    Current,
    /// The candidate at this index.
    Candidate(usize),
}

impl PlatformDisplayMode {
    /// Creates a snapshot with mode id 0.
    pub fn new(
        width: i64,
        height: i64,
        pixel_width: i64,
        pixel_height: i64,
        refresh_rate: f64,
    ) -> Self {
        Self {
            id: 0,
            width,
            height,
            pixel_width,
            pixel_height,
            refresh_rate,
        }
    }

    /// Snapshot of a CoreGraphics display mode.
    pub fn from_cg(mode: &CGDisplayMode) -> Self {
        Self {
            id: CGDisplayMode::io_display_mode_id(Some(mode)),
            width: CGDisplayMode::width(Some(mode)) as i64,
            height: CGDisplayMode::height(Some(mode)) as i64,
            pixel_width: CGDisplayMode::pixel_width(Some(mode)) as i64,
            pixel_height: CGDisplayMode::pixel_height(Some(mode)) as i64,
            refresh_rate: CGDisplayMode::refresh_rate(Some(mode)),
        }
    }

    /// Builds a snapshot from the saved dictionary values (keys `id`, `width`, `height`,
    /// `pixelWidth`, `pixelHeight`, `refreshRate`); `None` when `id` does not fit in 32 bits.
    pub fn from_dictionary(
        id: i64,
        width: i64,
        height: i64,
        pixel_width: i64,
        pixel_height: i64,
        refresh_rate: f64,
    ) -> Option<Self> {
        let id = i32::try_from(id).ok()?;
        Some(Self {
            id,
            width,
            height,
            pixel_width,
            pixel_height,
            refresh_rate,
        })
    }

    /// Whether `mode` has the same size, pixel size and refresh rate (within 0.01 Hz).
    pub fn matches(&self, mode: &PlatformDisplayMode) -> bool {
        self.width == mode.width
            && self.height == mode.height
            && self.pixel_width == mode.pixel_width
            && self.pixel_height == mode.pixel_height
            && (mode.refresh_rate - self.refresh_rate).abs() < 0.01
    }

    /// Index of the mode to restore: the matching mode with the same id, else the first match.
    pub fn restored_index(&self, modes: &[PlatformDisplayMode]) -> Option<usize> {
        let candidates: Vec<usize> = (0..modes.len())
            .filter(|&i| self.matches(&modes[i]))
            .collect();
        candidates
            .iter()
            .copied()
            .find(|&i| modes[i].id == self.id)
            .or_else(|| candidates.first().copied())
    }

    /// Mode to restore among `modes`, see [`Self::restored_index`].
    pub fn restored(
        &self,
        modes: &[CFRetained<CGDisplayMode>],
    ) -> Option<CFRetained<CGDisplayMode>> {
        let snapshots: Vec<PlatformDisplayMode> = modes.iter().map(|m| Self::from_cg(m)).collect();
        self.restored_index(&snapshots).map(|i| modes[i].clone())
    }

    /// All modes of a display, low-resolution duplicates included.
    pub fn available(display: CGDirectDisplayID) -> Vec<CFRetained<CGDisplayMode>> {
        // SAFETY: reading an immutable CoreGraphics constant.
        let key: &CFString = unsafe { kCGDisplayShowDuplicateLowResolutionModes };
        let options =
            CFDictionary::<CFString, CFBoolean>::from_slices(&[key], &[CFBoolean::new(true)]);
        // SAFETY: the options dictionary maps a CFString key to a CFBoolean, as documented.
        let Some(array) =
            (unsafe { CGDisplayCopyAllDisplayModes(display, Some(options.as_opaque())) })
        else {
            return Vec::new();
        };
        // SAFETY: CGDisplayCopyAllDisplayModes returns an array of CGDisplayMode.
        let array: CFRetained<CFArray<CGDisplayMode>> =
            unsafe { CFRetained::cast_unchecked(array) };
        array.to_vec()
    }

    /// Whether the display is rotated so that its bounds swap the mode's width and height.
    pub fn swaps_axes(display: CGDirectDisplayID, mode: &CGDisplayMode) -> bool {
        let size = CGDisplayBounds(display).size;
        Self::swaps_axes_for_size(
            size.width,
            size.height,
            CGDisplayMode::width(Some(mode)) as i64,
            CGDisplayMode::height(Some(mode)) as i64,
        )
    }

    /// Pure form of [`Self::swaps_axes`] on the display bounds size and the mode size.
    pub fn swaps_axes_for_size(
        bounds_width: f64,
        bounds_height: f64,
        mode_width: i64,
        mode_height: i64,
    ) -> bool {
        mode_width != mode_height
            && bounds_width as i64 == mode_height
            && bounds_height as i64 == mode_width
    }

    /// Whether `rate` may replace `current_rate`: equal within 0.1 Hz, or at least
    /// min(current or 60, 60) - 0.1 Hz.
    pub fn is_refresh_rate_compatible(rate: f64, current_rate: f64) -> bool {
        if (rate - current_rate).abs() < 0.1 {
            return true;
        }
        let preferred_rate = if current_rate > 0.0 {
            current_rate
        } else {
            60.0
        };
        let minimum_rate = min_keeping_first(preferred_rate, 60.0) - 0.1;
        rate >= minimum_rate
    }

    /// `[width, height, scale]` list of 1x and 2x modes offered for a display, current first.
    pub fn compatible_modes_on_display(
        display: CGDirectDisplayID,
        current: &CGDisplayMode,
    ) -> Vec<[i64; 3]> {
        let swap = Self::swaps_axes(display, current);
        let candidates: Vec<(PlatformDisplayMode, bool)> = Self::available(display)
            .iter()
            .map(|m| {
                (
                    Self::from_cg(m),
                    CGDisplayMode::is_usable_for_desktop_gui(Some(m)),
                )
            })
            .collect();
        Self::compatible_modes(&Self::from_cg(current), &candidates, swap)
    }

    /// Pure form of [`Self::compatible_modes_on_display`]: candidates are `(mode, usable)`.
    pub fn compatible_modes(
        current: &PlatformDisplayMode,
        candidates: &[(PlatformDisplayMode, bool)],
        swap: bool,
    ) -> Vec<[i64; 3]> {
        let mut seen = std::collections::HashSet::<u64>::new();
        let mut result: Vec<[i64; 3]> = Vec::new();
        let mut append_if_valid = |mode: &PlatformDisplayMode| {
            let scale: i64 =
                if mode.pixel_width == mode.width * 2 && mode.pixel_height == mode.height * 2 {
                    2
                } else if mode.pixel_width == mode.width && mode.pixel_height == mode.height {
                    1
                } else {
                    return;
                };
            let width = if swap { mode.height } else { mode.width };
            let height = if swap { mode.width } else { mode.height };
            let key = ((width as u64) << 34) | ((height as u64) << 2) | scale as u64;
            if seen.insert(key) {
                result.push([width, height, scale]);
            }
        };
        append_if_valid(current);
        for (mode, usable) in candidates {
            if *usable && Self::is_refresh_rate_compatible(mode.refresh_rate, current.refresh_rate)
            {
                append_if_valid(mode);
            }
        }
        result
    }

    /// Mode of a display for a requested size and density, or `None` when none fits.
    pub fn matching_on_display(
        display: CGDirectDisplayID,
        current: &CFRetained<CGDisplayMode>,
        width: i64,
        height: i64,
        hi_dpi: bool,
    ) -> Option<CFRetained<CGDisplayMode>> {
        let swap = Self::swaps_axes(display, current);
        let modes = Self::available(display);
        let candidates: Vec<(PlatformDisplayMode, bool)> = modes
            .iter()
            .map(|m| {
                (
                    Self::from_cg(m),
                    CGDisplayMode::is_usable_for_desktop_gui(Some(m)),
                )
            })
            .collect();
        match Self::matching_choice(
            &Self::from_cg(current),
            &candidates,
            width,
            height,
            hi_dpi,
            swap,
        )? {
            ModeChoice::Current => Some(current.clone()),
            ModeChoice::Candidate(i) => Some(modes[i].clone()),
        }
    }

    /// Pure form of [`Self::matching_on_display`]: the current mode when it fits, else the
    /// first usable fitting mode at the current rate, else the usable fitting mode with a
    /// compatible rate closest to the current one (or 60 Hz when unspecified).
    pub fn matching_choice(
        current: &PlatformDisplayMode,
        candidates: &[(PlatformDisplayMode, bool)],
        width: i64,
        height: i64,
        hi_dpi: bool,
        swap: bool,
    ) -> Option<ModeChoice> {
        let logical_width = if swap { height } else { width };
        let logical_height = if swap { width } else { height };
        let scale = if hi_dpi { 2 } else { 1 };
        let fits = |mode: &PlatformDisplayMode| {
            mode.width == logical_width
                && mode.height == logical_height
                && mode.pixel_width == mode.width * scale
                && mode.pixel_height == mode.height * scale
        };
        if fits(current) {
            return Some(ModeChoice::Current);
        }
        let fitting: Vec<usize> = (0..candidates.len())
            .filter(|&i| fits(&candidates[i].0) && candidates[i].1)
            .collect();
        let rate = current.refresh_rate;
        if let Some(&same_rate) = fitting
            .iter()
            .find(|&&i| (candidates[i].0.refresh_rate - rate).abs() < 0.1)
        {
            return Some(ModeChoice::Candidate(same_rate));
        }
        let preferred_rate = if rate > 0.0 { rate } else { 60.0 };
        let mut best: Option<usize> = None;
        for &i in &fitting {
            if !Self::is_refresh_rate_compatible(candidates[i].0.refresh_rate, rate) {
                continue;
            }
            best = match best {
                None => Some(i),
                Some(b) => {
                    let d = (candidates[i].0.refresh_rate - preferred_rate).abs();
                    let db = (candidates[b].0.refresh_rate - preferred_rate).abs();
                    if d < db {
                        Some(i)
                    } else {
                        Some(b)
                    }
                }
            };
        }
        best.map(ModeChoice::Candidate)
    }

    /// Switches a display to `mode` for the login session.
    pub fn set(mode: &CGDisplayMode, display: CGDirectDisplayID) -> Result<(), PlatformError> {
        let mut config: CGDisplayConfigRef = std::ptr::null_mut();
        // SAFETY: `config` is a valid out pointer.
        if unsafe { CGBeginDisplayConfiguration(&mut config) } != CGError::Success {
            return Err(PlatformError::internal("Cannot configure displays."));
        }
        // SAFETY: `config` was returned by CGBeginDisplayConfiguration; no options dictionary.
        let result =
            unsafe { CGConfigureDisplayWithDisplayMode(config, display, Some(mode), None) };
        if result != CGError::Success {
            // SAFETY: `config` is an open configuration.
            unsafe { CGCancelDisplayConfiguration(config) };
            return Err(PlatformError::internal(format!(
                "macOS could not set this display mode ({}).",
                result.0
            )));
        }
        // SAFETY: `config` is an open configuration.
        let commit =
            unsafe { CGCompleteDisplayConfiguration(config, CGConfigureOption::ForSession) };
        if commit != CGError::Success {
            return Err(PlatformError::internal(format!(
                "macOS could not apply this display mode ({}).",
                commit.0
            )));
        }
        Ok(())
    }
}

/// The smaller of `x` and `y`; returns `x` unless `y < x`, so a NaN `x` is kept and a NaN `y`
/// is ignored (`f64::min` would ignore a NaN `x`).
fn min_keeping_first(x: f64, y: f64) -> f64 {
    if y < x {
        y
    } else {
        x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(w: i64, h: i64, pw: i64, ph: i64, r: f64) -> PlatformDisplayMode {
        PlatformDisplayMode::new(w, h, pw, ph, r)
    }

    // Port of DropTargetTests.testCompatibleDisplayModesFilteringAndDedup.
    #[test]
    fn compatible_display_modes_filtering_and_dedup() {
        let current = m(1920, 1080, 3840, 2160, 120.0);
        let candidates = vec![
            (m(1920, 1080, 3840, 2160, 60.0), true),
            (m(1920, 1080, 1920, 1080, 60.0), true),
            (m(1920, 1080, 1920, 1080, 120.0), true),
            (m(2560, 1440, 5120, 2880, 30.0), true),
            (m(1280, 720, 1280, 720, 60.0), false),
            (m(1000, 500, 1500, 750, 60.0), true),
            (m(1440, 900, 2880, 1800, 60.0), true),
        ];
        let modes = PlatformDisplayMode::compatible_modes(&current, &candidates, false);
        assert_eq!(
            modes,
            vec![[1920, 1080, 2], [1920, 1080, 1], [1440, 900, 2]]
        );

        let swapped = PlatformDisplayMode::compatible_modes(&current, &candidates, true);
        assert_eq!(
            swapped,
            vec![[1080, 1920, 2], [1080, 1920, 1], [900, 1440, 2]]
        );

        assert!(PlatformDisplayMode::is_refresh_rate_compatible(0.0, 0.0));
        assert!(PlatformDisplayMode::is_refresh_rate_compatible(60.0, 0.0));
        assert!(!PlatformDisplayMode::is_refresh_rate_compatible(30.0, 0.0));
    }

    #[test]
    fn refresh_rate_floor_follows_current_rate_up_to_60() {
        // A 30 Hz display accepts 30 Hz and anything above 29.9 Hz.
        assert!(PlatformDisplayMode::is_refresh_rate_compatible(30.0, 30.0));
        assert!(PlatformDisplayMode::is_refresh_rate_compatible(29.95, 30.0));
        assert!(!PlatformDisplayMode::is_refresh_rate_compatible(29.8, 30.0));
        // A 120 Hz display still accepts 60 Hz modes but not 50 Hz.
        assert!(PlatformDisplayMode::is_refresh_rate_compatible(
            59.94, 120.0
        ));
        assert!(!PlatformDisplayMode::is_refresh_rate_compatible(
            50.0, 120.0
        ));
        assert!(PlatformDisplayMode::is_refresh_rate_compatible(
            120.05, 120.0
        ));
    }

    #[test]
    fn current_mode_is_first_even_when_not_usable_and_fractional_current_is_skipped() {
        let current = m(1512, 982, 3024, 1964, 120.0);
        let modes = PlatformDisplayMode::compatible_modes(&current, &[], false);
        assert_eq!(modes, vec![[1512, 982, 2]]);
        let fractional = m(1000, 500, 1500, 750, 60.0);
        assert!(PlatformDisplayMode::compatible_modes(&fractional, &[], false).is_empty());
    }

    #[test]
    fn matching_returns_current_when_it_fits() {
        let current = m(1920, 1080, 3840, 2160, 60.0);
        let choice = PlatformDisplayMode::matching_choice(&current, &[], 1920, 1080, true, false);
        assert_eq!(choice, Some(ModeChoice::Current));
        // Same size at 1x does not fit a 2x current mode.
        let choice = PlatformDisplayMode::matching_choice(&current, &[], 1920, 1080, false, false);
        assert_eq!(choice, None);
    }

    #[test]
    fn matching_prefers_same_rate_then_closest_compatible_rate() {
        let current = m(1512, 982, 3024, 1964, 120.0);
        let candidates = vec![
            (m(1280, 800, 2560, 1600, 60.0), true),
            (m(1280, 800, 2560, 1600, 100.0), true),
            (m(1280, 800, 2560, 1600, 120.0), false),
            (m(1280, 800, 2560, 1600, 119.98), true),
            (m(1280, 800, 1280, 800, 120.0), true),
        ];
        let choice =
            PlatformDisplayMode::matching_choice(&current, &candidates, 1280, 800, true, false);
        assert_eq!(choice, Some(ModeChoice::Candidate(3)));

        let without_same = &candidates[..3];
        let choice =
            PlatformDisplayMode::matching_choice(&current, without_same, 1280, 800, true, false);
        assert_eq!(choice, Some(ModeChoice::Candidate(1)));

        let choice =
            PlatformDisplayMode::matching_choice(&current, &candidates, 1280, 800, false, false);
        assert_eq!(choice, Some(ModeChoice::Candidate(4)));
    }

    #[test]
    fn matching_ties_keep_the_first_and_rejects_slow_rates() {
        let current = m(1920, 1080, 1920, 1080, 0.0);
        let candidates = vec![
            (m(1280, 720, 1280, 720, 30.0), true),
            (m(1280, 720, 1280, 720, 75.0), true),
            (m(1280, 720, 1280, 720, 45.0), true),
        ];
        // Unspecified current rate prefers 60 Hz; 30 and 45 Hz fail the 59.9 Hz floor.
        let choice =
            PlatformDisplayMode::matching_choice(&current, &candidates, 1280, 720, false, false);
        assert_eq!(choice, Some(ModeChoice::Candidate(1)));

        let current = m(1920, 1080, 1920, 1080, 60.0);
        let candidates = vec![
            (m(1280, 720, 1280, 720, 50.0), true),
            (m(1280, 720, 1280, 720, 70.0), true),
            (m(1280, 720, 1280, 720, 50.0), true),
        ];
        // 70 Hz is the only rate at or above the 59.9 Hz floor.
        let choice =
            PlatformDisplayMode::matching_choice(&current, &candidates, 1280, 720, false, false);
        assert_eq!(choice, Some(ModeChoice::Candidate(1)));

        let current = m(1920, 1080, 1920, 1080, 60.0);
        let candidates = vec![
            (m(1280, 720, 1280, 720, 75.0), true),
            (m(1280, 720, 1280, 720, 45.0), true),
            (m(1280, 720, 1280, 720, 75.0), true),
        ];
        let choice =
            PlatformDisplayMode::matching_choice(&current, &candidates, 1280, 720, false, false);
        assert_eq!(choice, Some(ModeChoice::Candidate(0)));
    }

    #[test]
    fn matching_swaps_requested_axes_on_rotated_displays() {
        let current = m(1920, 1080, 1920, 1080, 60.0);
        let candidates = vec![(m(1280, 720, 1280, 720, 60.0), true)];
        // A portrait viewer asks for 720 x 1280 on a display rotated by 90 degrees.
        let choice =
            PlatformDisplayMode::matching_choice(&current, &candidates, 720, 1280, false, true);
        assert_eq!(choice, Some(ModeChoice::Candidate(0)));
        let choice =
            PlatformDisplayMode::matching_choice(&current, &candidates, 720, 1280, false, false);
        assert_eq!(choice, None);
    }

    #[test]
    fn swaps_axes_only_for_rotated_non_square_modes() {
        assert!(PlatformDisplayMode::swaps_axes_for_size(
            1080.0, 1920.0, 1920, 1080
        ));
        assert!(!PlatformDisplayMode::swaps_axes_for_size(
            1920.0, 1080.0, 1920, 1080
        ));
        assert!(!PlatformDisplayMode::swaps_axes_for_size(
            1000.0, 1000.0, 1000, 1000
        ));
        assert!(PlatformDisplayMode::swaps_axes_for_size(
            1080.9, 1920.2, 1920, 1080
        ));
    }

    #[test]
    fn matches_and_restored_index() {
        let mut saved = m(1920, 1080, 3840, 2160, 60.0);
        saved.id = 7;
        assert!(saved.matches(&m(1920, 1080, 3840, 2160, 60.005)));
        assert!(!saved.matches(&m(1920, 1080, 3840, 2160, 60.02)));
        assert!(!saved.matches(&m(1920, 1080, 1920, 1080, 60.0)));

        let mut a = m(1920, 1080, 3840, 2160, 60.0);
        a.id = 3;
        let mut b = m(1920, 1080, 3840, 2160, 60.0);
        b.id = 7;
        let c = m(1280, 720, 1280, 720, 60.0);
        assert_eq!(saved.restored_index(&[c, a, b]), Some(2));
        assert_eq!(saved.restored_index(&[c, a]), Some(1));
        assert_eq!(saved.restored_index(&[c]), None);
    }

    #[test]
    fn from_dictionary_requires_a_32_bit_id() {
        assert!(PlatformDisplayMode::from_dictionary(5, 1, 1, 1, 1, 60.0).is_some());
        assert!(
            PlatformDisplayMode::from_dictionary(i64::from(i32::MAX) + 1, 1, 1, 1, 1, 60.0)
                .is_none()
        );
        assert!(
            PlatformDisplayMode::from_dictionary(i64::from(i32::MIN), 1, 1, 1, 1, 60.0).is_some()
        );
    }
}
