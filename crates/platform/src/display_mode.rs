//! Display mode snapshots, mode listing, "match screen" selection and mode switching.

use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString};
use objc2_core_graphics::{
    kCGDisplayShowDuplicateLowResolutionModes, CGBeginDisplayConfiguration,
    CGCancelDisplayConfiguration, CGCompleteDisplayConfiguration,
    CGConfigureDisplayWithDisplayMode, CGConfigureOption, CGDisplayBounds, CGDisplayConfigRef,
    CGDisplayCopyAllDisplayModes, CGDisplayMode, CGError,
};

use crate::cg::CGDirectDisplayID;
use crate::SystemError;

/// Snapshot of a display mode, as saved in the settings file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenMode {
    /// IOKit display mode id.
    pub id: i32,
    /// Width in points.
    pub width: i64,
    /// Height in points.
    pub height: i64,
    /// Width in pixels.
    pub native_width: i64,
    /// Height in pixels.
    pub native_height: i64,
    /// Refresh rate in Hz, 0 when unspecified.
    pub hz: f64,
}

/// Mode picked by [`ScreenMode::matching_choice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeChoice {
    /// The current mode already fits.
    Current,
    /// The candidate at this index.
    Candidate(usize),
}

impl ScreenMode {
    /// Creates a snapshot with mode id 0.
    pub fn new(width: i64, height: i64, native_width: i64, native_height: i64, hz: f64) -> Self {
        Self {
            id: 0,
            width,
            height,
            native_width,
            native_height,
            hz,
        }
    }

    /// Snapshot of a CoreGraphics display mode.
    pub fn from_cg(mode: &CGDisplayMode) -> Self {
        Self {
            id: CGDisplayMode::io_display_mode_id(Some(mode)),
            width: CGDisplayMode::width(Some(mode)) as i64,
            height: CGDisplayMode::height(Some(mode)) as i64,
            native_width: CGDisplayMode::pixel_width(Some(mode)) as i64,
            native_height: CGDisplayMode::pixel_height(Some(mode)) as i64,
            hz: CGDisplayMode::refresh_rate(Some(mode)),
        }
    }

    /// Builds a snapshot from the saved dictionary values (keys `id`, `width`, `height`,
    /// `pixelWidth`, `pixelHeight`, `refreshRate`); `None` when `id` does not fit in 32 bits.
    pub fn from_dictionary(
        id: i64,
        width: i64,
        height: i64,
        native_width: i64,
        native_height: i64,
        hz: f64,
    ) -> Option<Self> {
        let id = i32::try_from(id).ok()?;
        Some(Self {
            id,
            width,
            height,
            native_width,
            native_height,
            hz,
        })
    }

    /// Whether `mode` has the same size, pixel size and refresh rate (within 0.01 Hz).
    pub fn matches(&self, mode: &ScreenMode) -> bool {
        self.width == mode.width
            && self.height == mode.height
            && self.native_width == mode.native_width
            && self.native_height == mode.native_height
            && (mode.hz - self.hz).abs() < 0.01
    }

    /// Index of the mode to restore: the matching mode with the same id, else the first match.
    pub fn restored_index(&self, modes: &[ScreenMode]) -> Option<usize> {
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
        let snapshots: Vec<ScreenMode> = modes.iter().map(|m| Self::from_cg(m)).collect();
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
    pub fn is_quarter_turn(display: CGDirectDisplayID, mode: &CGDisplayMode) -> bool {
        let size = CGDisplayBounds(display).size;
        Self::swaps_axes_for_size(
            size.width,
            size.height,
            CGDisplayMode::width(Some(mode)) as i64,
            CGDisplayMode::height(Some(mode)) as i64,
        )
    }

    /// Pure form of [`Self::is_quarter_turn`] on the display bounds size and the mode size.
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
    pub fn rate_fits(rate: f64, current_rate: f64) -> bool {
        if (rate - current_rate).abs() < 0.1 {
            return true;
        }
        let wanted_hz = if current_rate > 0.0 {
            current_rate
        } else {
            60.0
        };
        let lowest_hz = min_keeping_first(wanted_hz, 60.0) - 0.1;
        rate >= lowest_hz
    }

    /// `[width, height, scale]` list of 1x and 2x modes offered for a display, current first.
    pub fn compatible_modes_on_display(
        display: CGDirectDisplayID,
        current: &CGDisplayMode,
    ) -> Vec<[i64; 3]> {
        let swap = Self::is_quarter_turn(display, current);
        let candidates: Vec<(ScreenMode, bool)> = Self::available(display)
            .iter()
            .map(|m| {
                (
                    Self::from_cg(m),
                    CGDisplayMode::is_usable_for_desktop_gui(Some(m)),
                )
            })
            .collect();
        Self::matching_modes(&Self::from_cg(current), &candidates, swap)
    }

    /// Pure form of [`Self::compatible_modes_on_display`]: candidates are `(mode, usable)`.
    pub fn matching_modes(
        current: &ScreenMode,
        candidates: &[(ScreenMode, bool)],
        swap: bool,
    ) -> Vec<[i64; 3]> {
        let mut seen = std::collections::HashSet::<u64>::new();
        let mut result: Vec<[i64; 3]> = Vec::new();
        let mut push_usable = |mode: &ScreenMode| {
            let scale: i64 =
                if mode.native_width == mode.width * 2 && mode.native_height == mode.height * 2 {
                    2
                } else if mode.native_width == mode.width && mode.native_height == mode.height {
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
        push_usable(current);
        for (mode, usable) in candidates {
            if *usable && Self::rate_fits(mode.hz, current.hz) {
                push_usable(mode);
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
        retina: bool,
    ) -> Option<CFRetained<CGDisplayMode>> {
        let swap = Self::is_quarter_turn(display, current);
        let modes = Self::available(display);
        let candidates: Vec<(ScreenMode, bool)> = modes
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
            retina,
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
        current: &ScreenMode,
        candidates: &[(ScreenMode, bool)],
        width: i64,
        height: i64,
        retina: bool,
        swap: bool,
    ) -> Option<ModeChoice> {
        let points_wide = if swap { height } else { width };
        let points_high = if swap { width } else { height };
        let scale = if retina { 2 } else { 1 };
        let fits = |mode: &ScreenMode| {
            mode.width == points_wide
                && mode.height == points_high
                && mode.native_width == mode.width * scale
                && mode.native_height == mode.height * scale
        };
        if fits(current) {
            return Some(ModeChoice::Current);
        }
        let fitting: Vec<usize> = (0..candidates.len())
            .filter(|&i| fits(&candidates[i].0) && candidates[i].1)
            .collect();
        let rate = current.hz;
        if let Some(&same_rate) = fitting
            .iter()
            .find(|&&i| (candidates[i].0.hz - rate).abs() < 0.1)
        {
            return Some(ModeChoice::Candidate(same_rate));
        }
        let wanted_hz = if rate > 0.0 { rate } else { 60.0 };
        let mut best: Option<usize> = None;
        for &i in &fitting {
            if !Self::rate_fits(candidates[i].0.hz, rate) {
                continue;
            }
            best = match best {
                None => Some(i),
                Some(b) => {
                    let d = (candidates[i].0.hz - wanted_hz).abs();
                    let db = (candidates[b].0.hz - wanted_hz).abs();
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
    pub fn set(mode: &CGDisplayMode, display: CGDirectDisplayID) -> Result<(), SystemError> {
        let mut config: CGDisplayConfigRef = std::ptr::null_mut();
        // SAFETY: `config` is a valid out pointer.
        if unsafe { CGBeginDisplayConfiguration(&mut config) } != CGError::Success {
            return Err(SystemError::internal(
                "Displays cannot be configured right now.",
            ));
        }
        // SAFETY: `config` was returned by CGBeginDisplayConfiguration; no options dictionary.
        let result =
            unsafe { CGConfigureDisplayWithDisplayMode(config, display, Some(mode), None) };
        if result != CGError::Success {
            // SAFETY: `config` is an open configuration.
            unsafe { CGCancelDisplayConfiguration(config) };
            return Err(SystemError::internal(format!(
                "macOS could not set this display mode ({}).",
                result.0
            )));
        }
        // SAFETY: `config` is an open configuration.
        let commit =
            unsafe { CGCompleteDisplayConfiguration(config, CGConfigureOption::ForSession) };
        if commit != CGError::Success {
            return Err(SystemError::internal(format!(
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
#[path = "display_mode_tests.rs"]
mod tests;
