//! Display settings saved between launches and the display rows of the API, shared by every
//! system.

use std::collections::BTreeMap;

use crate::mode::ScreenMode;
use crate::SystemError;

/// Stable id and settings key of the virtual display.
pub const VIRTUAL_DISPLAY_KEY: &str = "virtual";

/// Saved virtual display size (settings keys `width`, `height`, `hiDPI`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualSize {
    /// Width in points.
    pub width: i64,
    /// Height in points.
    pub height: i64,
    /// Whether the display renders at 2x.
    pub retina: bool,
}

/// Display part of the settings file: keys `virtualDisplay`, `originalModes`, `appliedModes`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplaySettings {
    /// Virtual display to recreate at launch.
    pub virtual_size: Option<VirtualSize>,
    /// Mode of each display before the first "match screen", by stable id.
    pub modes_before: Option<BTreeMap<String, ScreenMode>>,
    /// Mode applied by "match screen" to each physical display, by stable id.
    pub modes_set: Option<BTreeMap<String, ScreenMode>>,
}

/// Persistence of [`DisplaySettings`] in the shared settings file.
pub trait DisplaySettingsStore {
    /// Reads the settings; `Ok(None)` when the settings file does not exist, an error (status
    /// 400, "Expected a JSON object.") when it is not a JSON object. Entries that do not decode are
    /// dropped: an invalid `virtualDisplay` becomes `None`, invalid mode entries are skipped.
    fn load(&mut self) -> Result<Option<DisplaySettings>, SystemError>;
    /// Writes the three keys into the settings file, keeping its other keys; a `None` field
    /// removes its key.
    fn save(&mut self, settings: &DisplaySettings) -> Result<(), SystemError>;
}

/// In-memory store, for tests and for running without a settings file.
#[derive(Debug, Clone, Default)]
pub struct MemorySettingsStore {
    /// Last saved settings; `None` stands for a missing file.
    pub saved: Option<DisplaySettings>,
}

impl DisplaySettingsStore for MemorySettingsStore {
    fn load(&mut self) -> Result<Option<DisplaySettings>, SystemError> {
        Ok(self.saved.clone())
    }

    fn save(&mut self, settings: &DisplaySettings) -> Result<(), SystemError> {
        self.saved = Some(settings.clone());
        Ok(())
    }
}

/// One entry of the `displays` list of `/api/status` and the display routes.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayRow {
    /// `id`: stable id (lower-case UUID, or `virtual`).
    pub id: String,
    /// `name`: localized screen name.
    pub name: String,
    /// `width` in points, as seen on screen (rotation applied).
    pub width: i64,
    /// `height` in points, as seen on screen.
    pub height: i64,
    /// `pixelWidth`.
    pub native_width: i64,
    /// `pixelHeight`.
    pub native_height: i64,
    /// `refreshRate` in Hz.
    pub hz: f64,
    /// `primary`: the main display.
    pub primary: bool,
    /// `isVirtual`.
    pub synthetic: bool,
    /// `canRestore`: a saved original mode differs from the current one.
    pub restorable: bool,
    /// `modes`: `[width, height, scale]` entries; absent for the virtual display.
    pub modes: Option<Vec<[i64; 3]>>,
}

impl DisplaySettings {
    /// These settings with `mode` recorded as the original mode of display `key` (unless one is
    /// recorded already) and `applied` as the mode "match screen" set.
    pub fn remembering(&self, mode: &ScreenMode, applied: Option<&ScreenMode>, key: &str) -> Self {
        let mut next = self.clone();
        let mut originals = next.modes_before.take().unwrap_or_default();
        originals.entry(key.to_string()).or_insert(*mode);
        next.modes_before = Some(originals);
        if let Some(applied) = applied {
            let mut applied_by_screen = next.modes_set.take().unwrap_or_default();
            applied_by_screen.insert(key.to_string(), *applied);
            next.modes_set = Some(applied_by_screen);
        }
        next
    }

    /// These settings without the saved modes of display `key`.
    pub fn forgetting(&self, key: &str) -> Self {
        let mut next = self.clone();
        if let Some(m) = next.modes_before.as_mut() {
            m.remove(key);
        }
        if let Some(m) = next.modes_set.as_mut() {
            m.remove(key);
        }
        next
    }
}
