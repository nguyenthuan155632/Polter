//! CoreGraphics display modes: snapshots, listing, "match screen" lookup and switching.

use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString};
use objc2_core_graphics::{
    kCGDisplayShowDuplicateLowResolutionModes, CGBeginDisplayConfiguration,
    CGCancelDisplayConfiguration, CGCompleteDisplayConfiguration,
    CGConfigureDisplayWithDisplayMode, CGConfigureOption, CGDisplayBounds, CGDisplayConfigRef,
    CGDisplayCopyAllDisplayModes, CGDisplayMode, CGError,
};

use crate::cg::CGDirectDisplayID;
use crate::mode::{ModeChoice, ScreenMode};
use crate::SystemError;

impl ScreenMode {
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
