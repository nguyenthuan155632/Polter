//! Display list rows, "match screen", mode restore and the persistent virtual display.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{CFRetained, CGPoint, CGRect};
use objc2_core_graphics::{
    kCGNullDirectDisplay, CGBeginDisplayConfiguration, CGCompleteDisplayConfiguration,
    CGConfigureDisplayMirrorOfDisplay, CGConfigureDisplayOrigin, CGConfigureOption,
    CGDisplayBounds, CGDisplayConfigRef, CGDisplayCopyDisplayMode, CGDisplayMirrorsDisplay,
    CGDisplayMode, CGDisplaySetDisplayMode, CGError, CGMainDisplayID,
};
use objc2_foundation::{NSNumber, NSString};
use polter_brand::APP_NAME;

use crate::cg::{
    connected_screens, display_is_in_mirror_set, display_uuid_string, wait, CGDirectDisplayID,
};
use crate::display_mode::ScreenMode;
use crate::virtual_monitor::VirtualMonitor;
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

/// Display ids of `NSScreen.screens`, in AppKit order (main screen first).
pub fn screen_display_ids(mtm: MainThreadMarker) -> Vec<CGDirectDisplayID> {
    NSScreen::screens(mtm)
        .iter()
        .filter_map(|s| native_screen_id(&s))
        .collect()
}

fn native_screen_id(screen: &NSScreen) -> Option<CGDirectDisplayID> {
    let key = NSString::from_str("NSScreenNumber");
    let value = screen.deviceDescription().objectForKey(&key)?;
    let number: Retained<NSNumber> = value.downcast().ok()?;
    Some(number.unsignedIntValue())
}

struct Prepared {
    created_screen: Option<VirtualMonitor>,
    bounds: HashMap<CGDirectDisplayID, CGRect>,
    stored_modes: HashMap<CGDirectDisplayID, CFRetained<CGDisplayMode>>,
    origin: CGPoint,
}

fn mode_id(mode: &CGDisplayMode) -> i32 {
    CGDisplayMode::io_display_mode_id(Some(mode))
}

fn current_mode_id(id: CGDirectDisplayID) -> Option<i32> {
    CGDisplayCopyDisplayMode(id).map(|m| mode_id(&m))
}

fn high_x(rect: &CGRect) -> f64 {
    if rect.size.width < 0.0 {
        rect.origin.x
    } else {
        rect.origin.x + rect.size.width
    }
}

/// Displays service: list rows, mode matching and restore, and the virtual display.
pub struct ScreenSet<S: DisplaySettingsStore> {
    mtm: MainThreadMarker,
    store: S,
    monitor: Option<VirtualMonitor>,
    virtual_in_progress: bool,
    settings: DisplaySettings,
}

impl<S: DisplaySettingsStore> ScreenSet<S> {
    /// Creates the service; settings are read only by [`Self::revive_virtual`].
    pub fn new(mtm: MainThreadMarker, store: S) -> Self {
        Self {
            mtm,
            store,
            monitor: None,
            virtual_in_progress: false,
            settings: DisplaySettings::default(),
        }
    }

    /// Settings as last loaded or saved.
    pub fn settings(&self) -> &DisplaySettings {
        &self.settings
    }

    /// Display id of the virtual display, if one exists.
    pub fn virtual_screen_id(&self) -> Option<CGDirectDisplayID> {
        self.monitor.as_ref().map(VirtualMonitor::display_id)
    }

    fn stored_virtual_spec(&mut self) -> Result<Option<VirtualSize>, SystemError> {
        match self.store.load()? {
            None => Ok(None),
            Some(settings) => {
                self.settings = settings;
                Ok(self.settings.virtual_size)
            }
        }
    }

    /// Loads the settings and recreates the saved virtual display, if any.
    pub fn revive_virtual(&mut self) -> Result<(), SystemError> {
        if let Some(spec) = self.stored_virtual_spec()? {
            self.apply(spec)?;
        }
        Ok(())
    }

    /// Creates or resizes the virtual display and saves it for the next launch.
    pub fn ensure_virtual(
        &mut self,
        width: i64,
        height: i64,
        retina: bool,
    ) -> Result<(), SystemError> {
        let spec = VirtualSize {
            width,
            height,
            retina,
        };
        self.apply(spec)?;
        let mut next = self.settings.clone();
        next.virtual_size = Some(spec);
        if let Some(m) = next.modes_before.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        if let Some(m) = next.modes_set.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        self.save(next)
    }

    /// Removes the virtual display and forgets it.
    pub fn drop_virtual(&mut self) -> Result<(), SystemError> {
        if self.virtual_in_progress {
            return Err(SystemError::new(
                "The virtual display is still being changed.",
                409,
            ));
        }
        let mut next = self.settings.clone();
        next.virtual_size = None;
        if let Some(m) = next.modes_before.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        if let Some(m) = next.modes_set.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        self.save(next)?;
        self.monitor = None;
        Ok(())
    }

    fn stage_virtual(&self, spec: VirtualSize) -> Result<Prepared, SystemError> {
        let limit: i64 = if spec.retina { 4096 } else { 8192 };
        if !(1..=limit).contains(&spec.width) || !(1..=limit).contains(&spec.height) {
            return Err(SystemError::internal(format!(
                "Display dimensions must be between 1 and {limit} pixels per side."
            )));
        }
        if self.virtual_in_progress {
            return Err(SystemError::new(
                "The virtual display is still being changed.",
                409,
            ));
        }
        let virtual_id = self.virtual_screen_id();
        let desktop: Vec<CGDirectDisplayID> = screen_display_ids(self.mtm)
            .into_iter()
            .filter(|&id| Some(id) != virtual_id)
            .collect();
        let mut bounds = HashMap::new();
        let mut stored_modes = HashMap::new();
        let mut rightmost_x: f64 = 0.0;
        for pid in desktop {
            let rect = CGDisplayBounds(pid);
            bounds.insert(pid, rect);
            if high_x(&rect) > rightmost_x {
                rightmost_x = high_x(&rect);
            }
            if let Some(m) = CGDisplayCopyDisplayMode(pid) {
                stored_modes.insert(pid, m);
            }
        }
        let origin = match virtual_id {
            Some(id) => CGDisplayBounds(id).origin,
            None => CGPoint::new(rightmost_x, 0.0),
        };
        let unavailable =
            || SystemError::internal("macOS refused the requested virtual display mode.");
        let created_screen = if self.monitor.is_some() {
            None
        } else {
            Some(VirtualMonitor::new(&format!("{APP_NAME} Display")).map_err(|_| unavailable())?)
        };
        let display = created_screen
            .as_ref()
            .or(self.monitor.as_ref())
            .ok_or_else(unavailable)?;
        let configured = display
            .configure(spec.width as usize, spec.height as usize, spec.retina)
            .unwrap_or(false);
        if !configured {
            return Err(unavailable());
        }
        Ok(Prepared {
            created_screen,
            bounds,
            stored_modes,
            origin,
        })
    }

    fn extend_onto(
        &self,
        id: CGDirectDisplayID,
        origin: CGPoint,
        bounds: &HashMap<CGDirectDisplayID, CGRect>,
    ) -> Result<(), SystemError> {
        let mut config: CGDisplayConfigRef = std::ptr::null_mut();
        // SAFETY: `config` is a valid out pointer.
        if unsafe { CGBeginDisplayConfiguration(&mut config) } != CGError::Success {
            return Err(SystemError::internal(
                "Displays cannot be configured right now.",
            ));
        }
        for other in connected_screens() {
            if CGDisplayMirrorsDisplay(other) != id {
                continue;
            }
            // SAFETY: `config` is an open configuration.
            unsafe { CGConfigureDisplayMirrorOfDisplay(config, other, kCGNullDirectDisplay) };
            if let Some(rect) = bounds.get(&other) {
                // SAFETY: `config` is an open configuration.
                unsafe {
                    CGConfigureDisplayOrigin(
                        config,
                        other,
                        rect.origin.x as i32,
                        rect.origin.y as i32,
                    )
                };
            }
        }
        // SAFETY: `config` is an open configuration.
        unsafe {
            CGConfigureDisplayMirrorOfDisplay(config, id, kCGNullDirectDisplay);
            CGConfigureDisplayOrigin(config, id, origin.x as i32, origin.y as i32);
        }
        // SAFETY: `config` is an open configuration.
        if unsafe { CGCompleteDisplayConfiguration(config, CGConfigureOption::ForSession) }
            != CGError::Success
        {
            return Err(SystemError::internal(
                "The desktop could not be extended to the virtual display.",
            ));
        }
        Ok(())
    }

    fn reapply_stored_modes(stored_modes: &HashMap<CGDirectDisplayID, CFRetained<CGDisplayMode>>) {
        for (&pid, saved) in stored_modes {
            if let Some(current) = CGDisplayCopyDisplayMode(pid) {
                if mode_id(&current) != mode_id(saved) {
                    // SAFETY: valid display mode, no options dictionary.
                    let _ = unsafe { CGDisplaySetDisplayMode(pid, Some(saved), None) };
                }
            }
        }
    }

    fn apply(&mut self, spec: VirtualSize) -> Result<(), SystemError> {
        let prepared = self.stage_virtual(spec)?;
        self.virtual_in_progress = true;
        let result = self.apply_prepared(spec, &prepared);
        self.virtual_in_progress = false;
        result?;
        if let Some(display) = prepared.created_screen {
            self.monitor = Some(display);
        }
        Ok(())
    }

    fn apply_prepared(&self, spec: VirtualSize, prepared: &Prepared) -> Result<(), SystemError> {
        let display = prepared
            .created_screen
            .as_ref()
            .or(self.monitor.as_ref())
            .ok_or_else(|| {
                SystemError::internal("macOS refused the requested virtual display mode.")
            })?;
        let id = display.display_id();
        let extend = || self.extend_onto(id, prepared.origin, &prepared.bounds);
        extend()?;
        let mut mode = Self::announced_mode(spec, id)?;
        if display_is_in_mirror_set(id) {
            extend()?;
        }
        if current_mode_id(id) != Some(mode_id(&mode)) {
            let mut latest_outcome = CGError::Success;
            for attempt in 0..5 {
                if attempt > 0 {
                    wait(Duration::from_millis(100));
                    if display_is_in_mirror_set(id) {
                        extend()?;
                    }
                    mode = Self::announced_mode(spec, id)?;
                    if current_mode_id(id) == Some(mode_id(&mode)) {
                        latest_outcome = CGError::Success;
                        break;
                    }
                }
                // SAFETY: valid display mode, no options dictionary.
                latest_outcome = unsafe { CGDisplaySetDisplayMode(id, Some(&mode), None) };
                if latest_outcome == CGError::Success {
                    break;
                }
            }
            if latest_outcome != CGError::Success {
                return Err(SystemError::internal(format!(
                    "macOS could not activate virtual display mode {} ({}).",
                    mode_id(&mode),
                    latest_outcome.0
                )));
            }
        }
        if display_is_in_mirror_set(id) {
            extend()?;
        }
        Self::reapply_stored_modes(&prepared.stored_modes);
        Ok(())
    }

    /// Waits up to 3 seconds for macOS to publish the virtual display mode of `spec`.
    fn announced_mode(
        spec: VirtualSize,
        id: CGDirectDisplayID,
    ) -> Result<CFRetained<CGDisplayMode>, SystemError> {
        let scale = if spec.retina { 2 } else { 1 };
        let lookup = || {
            ScreenMode::available(id).into_iter().find(|m| {
                let s = ScreenMode::from_cg(m);
                s.width == spec.width
                    && s.height == spec.height
                    && s.native_width == spec.width * scale
                    && s.native_height == spec.height * scale
            })
        };
        if let Some(mode) = lookup() {
            return Ok(mode);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            wait(Duration::from_millis(50));
            if let Some(mode) = lookup() {
                return Ok(mode);
            }
        }
        if let Some(mode) = lookup() {
            return Ok(mode);
        }
        let available: Vec<String> = ScreenMode::available(id)
            .iter()
            .map(|m| {
                let s = ScreenMode::from_cg(m);
                format!("{}×{}@{}", s.width, s.height, s.native_width)
            })
            .collect();
        Err(SystemError::internal(format!(
            "macOS did not publish {} × {} at {}×. Available modes: {}.",
            spec.width,
            spec.height,
            scale,
            available.join(", ")
        )))
    }

    fn save(&mut self, next: DisplaySettings) -> Result<(), SystemError> {
        self.store.save(&next)?;
        self.settings = next;
        Ok(())
    }

    fn persistent_key(&self, id: CGDirectDisplayID) -> Option<String> {
        if Some(id) == self.virtual_screen_id() {
            return Some(VIRTUAL_DISPLAY_KEY.to_string());
        }
        display_uuid_string(id)
    }

    /// Display id for an API id: `main`, `virtual` or a stable id.
    pub fn resolve(&self, id: &str) -> Option<CGDirectDisplayID> {
        if id == "main" {
            return Some(CGMainDisplayID());
        }
        if id == VIRTUAL_DISPLAY_KEY {
            return self.virtual_screen_id();
        }
        screen_display_ids(self.mtm)
            .into_iter()
            .find(|&d| self.persistent_key(d).as_deref() == Some(id))
    }

    /// "Match screen": switches a display to the viewer's size and density.
    pub fn match_mode(
        &mut self,
        id: CGDirectDisplayID,
        width: i64,
        height: i64,
        retina: bool,
    ) -> Result<(), SystemError> {
        let (Some(key), Some(current)) = (self.persistent_key(id), CGDisplayCopyDisplayMode(id))
        else {
            return Err(SystemError::new("That display is not available.", 404));
        };
        if width <= 0 || height <= 0 {
            return Err(SystemError::new(
                "Width and height must be greater than zero.",
                400,
            ));
        }
        let snapshot = ScreenMode::from_cg(&current);
        if Some(id) == self.virtual_screen_id() {
            let scale = if retina { 2 } else { 1 };
            if (width, height) == (snapshot.width, snapshot.height)
                && snapshot.native_width == snapshot.width * scale
                && snapshot.native_height == snapshot.height * scale
            {
                return Ok(());
            }
            let spec = VirtualSize {
                width,
                height,
                retina,
            };
            self.apply(spec)?;
            let mut next = self.remember_original(&snapshot, None, &key);
            next.virtual_size = Some(spec);
            return self.save(next);
        }

        let Some(target) = ScreenMode::matching_on_display(id, &current, width, height, retina)
        else {
            return Err(SystemError::new("No matching display mode", 422));
        };
        if mode_id(&target) == mode_id(&current) {
            return Ok(());
        }
        // The physical change lasts for the login session, including restarts.
        let next = self.remember_original(&snapshot, Some(&ScreenMode::from_cg(&target)), &key);
        self.save(next)?;
        ScreenMode::set(&target, id)
    }

    fn remember_original(
        &self,
        mode: &ScreenMode,
        applied: Option<&ScreenMode>,
        key: &str,
    ) -> DisplaySettings {
        let mut next = self.settings.clone();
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

    /// Puts physical displays back to their original modes, unless the user changed them since.
    pub fn revert_physical(&mut self) {
        let Some(originals) = self.settings.modes_before.as_ref() else {
            return;
        };
        if originals.is_empty() {
            return;
        }
        let keys: Vec<String> = originals
            .keys()
            .filter(|k| k.as_str() != VIRTUAL_DISPLAY_KEY)
            .cloned()
            .collect();
        for key in keys {
            if let Some(id) = self.resolve(&key) {
                if Some(id) != self.virtual_screen_id() {
                    let _ = self.undo_mode(id, true);
                }
            }
        }
    }

    /// Puts a display back to the mode it had before "match screen" and forgets the saved mode.
    pub fn undo_mode(
        &mut self,
        id: CGDirectDisplayID,
        unless_changed: bool,
    ) -> Result<(), SystemError> {
        let (Some(key), Some(current)) = (self.persistent_key(id), CGDisplayCopyDisplayMode(id))
        else {
            return Err(SystemError::new("That display is not available.", 404));
        };
        let Some(original) = self
            .settings
            .modes_before
            .as_ref()
            .and_then(|m| m.get(&key))
            .copied()
        else {
            return Ok(());
        };
        let snapshot = ScreenMode::from_cg(&current);
        if unless_changed {
            if let Some(applied) = self.settings.modes_set.as_ref().and_then(|m| m.get(&key)) {
                if !applied.matches(&snapshot) {
                    let next = self.forgetting(&key);
                    return self.save(next);
                }
            }
        }
        let mut revived_virtual = None;
        if !original.matches(&snapshot) {
            if Some(id) == self.virtual_screen_id() {
                let spec = VirtualSize {
                    width: original.width,
                    height: original.height,
                    retina: original.native_width > original.width,
                };
                self.apply(spec)?;
                revived_virtual = Some(spec);
            } else {
                let Some(target) = original.restored(&ScreenMode::available(id)) else {
                    return Err(SystemError::new(
                        "The display no longer offers its original mode.",
                        422,
                    ));
                };
                ScreenMode::set(&target, id)?;
            }
        }
        let mut next = self.forgetting(&key);
        if let Some(spec) = revived_virtual {
            next.virtual_size = Some(spec);
        }
        self.save(next)
    }

    fn forgetting(&self, key: &str) -> DisplaySettings {
        let mut next = self.settings.clone();
        if let Some(m) = next.modes_before.as_mut() {
            m.remove(key);
        }
        if let Some(m) = next.modes_set.as_mut() {
            m.remove(key);
        }
        next
    }

    /// Row of one display; `name` overrides the screen's localized name.
    pub fn row(&self, id: CGDirectDisplayID, name: Option<&str>) -> Option<DisplayRow> {
        let key = self.persistent_key(id)?;
        let mode = CGDisplayCopyDisplayMode(id)?;
        let synthetic = Some(id) == self.virtual_screen_id();
        let name = match name {
            Some(n) => Some(n.to_string()),
            None => NSScreen::screens(self.mtm)
                .iter()
                .find(|s| native_screen_id(s) == Some(id))
                .map(|s| s.localizedName().to_string()),
        };
        let swap = ScreenMode::is_quarter_turn(id, &mode);
        let m = ScreenMode::from_cg(&mode);
        let restorable = self
            .settings
            .modes_before
            .as_ref()
            .and_then(|o| o.get(&key))
            .map(|o| !o.matches(&m))
            .unwrap_or(false);
        Some(DisplayRow {
            id: key,
            name: name.unwrap_or_else(|| {
                if synthetic {
                    format!("{APP_NAME} Display")
                } else {
                    "Display".to_string()
                }
            }),
            width: if swap { m.height } else { m.width },
            height: if swap { m.width } else { m.height },
            native_width: if swap {
                m.native_height
            } else {
                m.native_width
            },
            native_height: if swap {
                m.native_width
            } else {
                m.native_height
            },
            hz: m.hz,
            primary: id == CGMainDisplayID(),
            synthetic,
            restorable,
            modes: if synthetic {
                None
            } else {
                Some(ScreenMode::compatible_modes_on_display(id, &mode))
            },
        })
    }

    /// Rows of all screens, plus the virtual display when AppKit does not list it yet.
    pub fn list(&self) -> Vec<DisplayRow> {
        let mut rows: Vec<DisplayRow> = NSScreen::screens(self.mtm)
            .iter()
            .filter_map(|screen| {
                native_screen_id(&screen)
                    .and_then(|id| self.row(id, Some(&screen.localizedName().to_string())))
            })
            .collect();
        if let Some(id) = self.virtual_screen_id() {
            if !rows.iter().any(|r| r.synthetic) {
                if let Some(pending) = self.row(id, None) {
                    rows.push(pending);
                }
            }
        }
        rows
    }
}
