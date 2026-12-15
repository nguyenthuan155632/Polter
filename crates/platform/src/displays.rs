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
    display_is_in_mirror_set, display_uuid_string, online_displays, wait, CGDirectDisplayID,
};
use crate::display_mode::PlatformDisplayMode;
use crate::virtual_monitor::VirtualMonitor;
use crate::PlatformError;

/// Stable id and settings key of the virtual display.
pub const VIRTUAL_DISPLAY_KEY: &str = "virtual";

/// Saved virtual display size (settings keys `width`, `height`, `hiDPI`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualSpec {
    /// Width in points.
    pub width: i64,
    /// Height in points.
    pub height: i64,
    /// Whether the display renders at 2x.
    pub hi_dpi: bool,
}

/// Display part of the settings file: keys `virtualDisplay`, `originalModes`, `appliedModes`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplaySettings {
    /// Virtual display to recreate at launch.
    pub virtual_display: Option<VirtualSpec>,
    /// Mode of each display before the first "match screen", by stable id.
    pub original_modes: Option<BTreeMap<String, PlatformDisplayMode>>,
    /// Mode applied by "match screen" to each physical display, by stable id.
    pub applied_modes: Option<BTreeMap<String, PlatformDisplayMode>>,
}

/// Persistence of [`DisplaySettings`] in the shared settings file.
pub trait DisplaySettingsStore {
    /// Reads the settings; `Ok(None)` when the settings file does not exist, an error (status
    /// 400, "Invalid JSON object.") when it is not a JSON object. Entries that do not decode are
    /// dropped: an invalid `virtualDisplay` becomes `None`, invalid mode entries are skipped.
    fn load(&mut self) -> Result<Option<DisplaySettings>, PlatformError>;
    /// Writes the three keys into the settings file, keeping its other keys; a `None` field
    /// removes its key.
    fn save(&mut self, settings: &DisplaySettings) -> Result<(), PlatformError>;
}

/// In-memory store, for tests and for running without a settings file.
#[derive(Debug, Clone, Default)]
pub struct MemorySettingsStore {
    /// Last saved settings; `None` stands for a missing file.
    pub saved: Option<DisplaySettings>,
}

impl DisplaySettingsStore for MemorySettingsStore {
    fn load(&mut self) -> Result<Option<DisplaySettings>, PlatformError> {
        Ok(self.saved.clone())
    }

    fn save(&mut self, settings: &DisplaySettings) -> Result<(), PlatformError> {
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
    pub pixel_width: i64,
    /// `pixelHeight`.
    pub pixel_height: i64,
    /// `refreshRate` in Hz.
    pub refresh_rate: f64,
    /// `primary`: the main display.
    pub primary: bool,
    /// `isVirtual`.
    pub is_virtual: bool,
    /// `canRestore`: a saved original mode differs from the current one.
    pub can_restore: bool,
    /// `modes`: `[width, height, scale]` entries; absent for the virtual display.
    pub modes: Option<Vec<[i64; 3]>>,
}

/// Display ids of `NSScreen.screens`, in AppKit order (main screen first).
pub fn screen_display_ids(mtm: MainThreadMarker) -> Vec<CGDirectDisplayID> {
    NSScreen::screens(mtm)
        .iter()
        .filter_map(|s| platform_display_id(&s))
        .collect()
}

fn platform_display_id(screen: &NSScreen) -> Option<CGDirectDisplayID> {
    let key = NSString::from_str("NSScreenNumber");
    let value = screen.deviceDescription().objectForKey(&key)?;
    let number: Retained<NSNumber> = value.downcast().ok()?;
    Some(number.unsignedIntValue())
}

struct Prepared {
    new_display: Option<VirtualMonitor>,
    bounds: HashMap<CGDirectDisplayID, CGRect>,
    saved_modes: HashMap<CGDirectDisplayID, CFRetained<CGDisplayMode>>,
    origin: CGPoint,
}

fn mode_id(mode: &CGDisplayMode) -> i32 {
    CGDisplayMode::io_display_mode_id(Some(mode))
}

fn current_mode_id(id: CGDirectDisplayID) -> Option<i32> {
    CGDisplayCopyDisplayMode(id).map(|m| mode_id(&m))
}

fn max_x(rect: &CGRect) -> f64 {
    if rect.size.width < 0.0 {
        rect.origin.x
    } else {
        rect.origin.x + rect.size.width
    }
}

/// Displays service: list rows, mode matching and restore, and the virtual display.
pub struct PlatformDisplays<S: DisplaySettingsStore> {
    mtm: MainThreadMarker,
    store: S,
    monitor: Option<VirtualMonitor>,
    configuring_virtual: bool,
    settings: DisplaySettings,
}

impl<S: DisplaySettingsStore> PlatformDisplays<S> {
    /// Creates the service; settings are read only by [`Self::restore_virtual`].
    pub fn new(mtm: MainThreadMarker, store: S) -> Self {
        Self {
            mtm,
            store,
            monitor: None,
            configuring_virtual: false,
            settings: DisplaySettings::default(),
        }
    }

    /// Settings as last loaded or saved.
    pub fn settings(&self) -> &DisplaySettings {
        &self.settings
    }

    /// Display id of the virtual display, if one exists.
    pub fn virtual_display_id(&self) -> Option<CGDirectDisplayID> {
        self.monitor.as_ref().map(VirtualMonitor::display_id)
    }

    fn load_saved_virtual_spec(&mut self) -> Result<Option<VirtualSpec>, PlatformError> {
        match self.store.load()? {
            None => Ok(None),
            Some(settings) => {
                self.settings = settings;
                Ok(self.settings.virtual_display)
            }
        }
    }

    /// Loads the settings and recreates the saved virtual display, if any.
    pub fn restore_virtual(&mut self) -> Result<(), PlatformError> {
        if let Some(spec) = self.load_saved_virtual_spec()? {
            self.apply(spec)?;
        }
        Ok(())
    }

    /// Creates or resizes the virtual display and saves it for the next launch.
    pub fn set_virtual(
        &mut self,
        width: i64,
        height: i64,
        hi_dpi: bool,
    ) -> Result<(), PlatformError> {
        let spec = VirtualSpec {
            width,
            height,
            hi_dpi,
        };
        self.apply(spec)?;
        let mut next = self.settings.clone();
        next.virtual_display = Some(spec);
        if let Some(m) = next.original_modes.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        if let Some(m) = next.applied_modes.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        self.save(next)
    }

    /// Removes the virtual display and forgets it.
    pub fn remove_virtual(&mut self) -> Result<(), PlatformError> {
        if self.configuring_virtual {
            return Err(PlatformError::new(
                "A virtual display change is in progress.",
                409,
            ));
        }
        let mut next = self.settings.clone();
        next.virtual_display = None;
        if let Some(m) = next.original_modes.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        if let Some(m) = next.applied_modes.as_mut() {
            m.remove(VIRTUAL_DISPLAY_KEY);
        }
        self.save(next)?;
        self.monitor = None;
        Ok(())
    }

    fn prepare_virtual_apply(&self, spec: VirtualSpec) -> Result<Prepared, PlatformError> {
        let limit: i64 = if spec.hi_dpi { 4096 } else { 8192 };
        if !(1..=limit).contains(&spec.width) || !(1..=limit).contains(&spec.height) {
            return Err(PlatformError::internal(format!(
                "Display dimensions must be between 1 and {limit} pixels per side."
            )));
        }
        if self.configuring_virtual {
            return Err(PlatformError::new(
                "A virtual display change is in progress.",
                409,
            ));
        }
        let monitor_id = self.virtual_display_id();
        let desktop: Vec<CGDirectDisplayID> = screen_display_ids(self.mtm)
            .into_iter()
            .filter(|&id| Some(id) != monitor_id)
            .collect();
        let mut bounds = HashMap::new();
        let mut saved_modes = HashMap::new();
        let mut right_edge: f64 = 0.0;
        for pid in desktop {
            let rect = CGDisplayBounds(pid);
            bounds.insert(pid, rect);
            if max_x(&rect) > right_edge {
                right_edge = max_x(&rect);
            }
            if let Some(m) = CGDisplayCopyDisplayMode(pid) {
                saved_modes.insert(pid, m);
            }
        }
        let origin = match monitor_id {
            Some(id) => CGDisplayBounds(id).origin,
            None => CGPoint::new(right_edge, 0.0),
        };
        let unavailable = || {
            PlatformError::internal("macOS could not activate the requested virtual display mode.")
        };
        let new_display = if self.monitor.is_some() {
            None
        } else {
            Some(VirtualMonitor::new(&format!("{APP_NAME} Display")).map_err(|_| unavailable())?)
        };
        let display = new_display
            .as_ref()
            .or(self.monitor.as_ref())
            .ok_or_else(unavailable)?;
        let configured = display
            .configure(spec.width as usize, spec.height as usize, spec.hi_dpi)
            .unwrap_or(false);
        if !configured {
            return Err(unavailable());
        }
        Ok(Prepared {
            new_display,
            bounds,
            saved_modes,
            origin,
        })
    }

    fn extend_display(
        &self,
        id: CGDirectDisplayID,
        origin: CGPoint,
        bounds: &HashMap<CGDirectDisplayID, CGRect>,
    ) -> Result<(), PlatformError> {
        let mut config: CGDisplayConfigRef = std::ptr::null_mut();
        // SAFETY: `config` is a valid out pointer.
        if unsafe { CGBeginDisplayConfiguration(&mut config) } != CGError::Success {
            return Err(PlatformError::internal("Cannot configure displays."));
        }
        for other in online_displays() {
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
            return Err(PlatformError::internal(
                "Could not extend the desktop onto the virtual display.",
            ));
        }
        Ok(())
    }

    fn restore_saved_modes(saved_modes: &HashMap<CGDirectDisplayID, CFRetained<CGDisplayMode>>) {
        for (&pid, saved) in saved_modes {
            if let Some(current) = CGDisplayCopyDisplayMode(pid) {
                if mode_id(&current) != mode_id(saved) {
                    // SAFETY: valid display mode, no options dictionary.
                    let _ = unsafe { CGDisplaySetDisplayMode(pid, Some(saved), None) };
                }
            }
        }
    }

    fn apply(&mut self, spec: VirtualSpec) -> Result<(), PlatformError> {
        let prepared = self.prepare_virtual_apply(spec)?;
        self.configuring_virtual = true;
        let result = self.apply_prepared(spec, &prepared);
        self.configuring_virtual = false;
        result?;
        if let Some(display) = prepared.new_display {
            self.monitor = Some(display);
        }
        Ok(())
    }

    fn apply_prepared(&self, spec: VirtualSpec, prepared: &Prepared) -> Result<(), PlatformError> {
        let display = prepared
            .new_display
            .as_ref()
            .or(self.monitor.as_ref())
            .ok_or_else(|| {
                PlatformError::internal(
                    "macOS could not activate the requested virtual display mode.",
                )
            })?;
        let id = display.display_id();
        let extend = || self.extend_display(id, prepared.origin, &prepared.bounds);
        extend()?;
        let mut mode = Self::published_mode(spec, id)?;
        if display_is_in_mirror_set(id) {
            extend()?;
        }
        if current_mode_id(id) != Some(mode_id(&mode)) {
            let mut last_result = CGError::Success;
            for attempt in 0..5 {
                if attempt > 0 {
                    wait(Duration::from_millis(100));
                    if display_is_in_mirror_set(id) {
                        extend()?;
                    }
                    mode = Self::published_mode(spec, id)?;
                    if current_mode_id(id) == Some(mode_id(&mode)) {
                        last_result = CGError::Success;
                        break;
                    }
                }
                // SAFETY: valid display mode, no options dictionary.
                last_result = unsafe { CGDisplaySetDisplayMode(id, Some(&mode), None) };
                if last_result == CGError::Success {
                    break;
                }
            }
            if last_result != CGError::Success {
                return Err(PlatformError::internal(format!(
                    "macOS could not activate virtual display mode {} ({}).",
                    mode_id(&mode),
                    last_result.0
                )));
            }
        }
        if display_is_in_mirror_set(id) {
            extend()?;
        }
        Self::restore_saved_modes(&prepared.saved_modes);
        Ok(())
    }

    /// Waits up to 3 seconds for macOS to publish the virtual display mode of `spec`.
    fn published_mode(
        spec: VirtualSpec,
        id: CGDirectDisplayID,
    ) -> Result<CFRetained<CGDisplayMode>, PlatformError> {
        let scale = if spec.hi_dpi { 2 } else { 1 };
        let lookup = || {
            PlatformDisplayMode::available(id).into_iter().find(|m| {
                let s = PlatformDisplayMode::from_cg(m);
                s.width == spec.width
                    && s.height == spec.height
                    && s.pixel_width == spec.width * scale
                    && s.pixel_height == spec.height * scale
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
        let available: Vec<String> = PlatformDisplayMode::available(id)
            .iter()
            .map(|m| {
                let s = PlatformDisplayMode::from_cg(m);
                format!("{}×{}@{}", s.width, s.height, s.pixel_width)
            })
            .collect();
        Err(PlatformError::internal(format!(
            "macOS did not publish {} × {} at {}×. Available modes: {}.",
            spec.width,
            spec.height,
            scale,
            available.join(", ")
        )))
    }

    fn save(&mut self, next: DisplaySettings) -> Result<(), PlatformError> {
        self.store.save(&next)?;
        self.settings = next;
        Ok(())
    }

    fn stable_id(&self, id: CGDirectDisplayID) -> Option<String> {
        if Some(id) == self.virtual_display_id() {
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
            return self.virtual_display_id();
        }
        screen_display_ids(self.mtm)
            .into_iter()
            .find(|&d| self.stable_id(d).as_deref() == Some(id))
    }

    /// "Match screen": switches a display to the viewer's size and density.
    pub fn match_mode(
        &mut self,
        id: CGDirectDisplayID,
        width: i64,
        height: i64,
        hi_dpi: bool,
    ) -> Result<(), PlatformError> {
        let (Some(key), Some(current)) = (self.stable_id(id), CGDisplayCopyDisplayMode(id)) else {
            return Err(PlatformError::new("This display is unavailable.", 404));
        };
        if width <= 0 || height <= 0 {
            return Err(PlatformError::new(
                "The display size must be positive.",
                400,
            ));
        }
        let snapshot = PlatformDisplayMode::from_cg(&current);
        if Some(id) == self.virtual_display_id() {
            let scale = if hi_dpi { 2 } else { 1 };
            if (width, height) == (snapshot.width, snapshot.height)
                && snapshot.pixel_width == snapshot.width * scale
                && snapshot.pixel_height == snapshot.height * scale
            {
                return Ok(());
            }
            let spec = VirtualSpec {
                width,
                height,
                hi_dpi,
            };
            self.apply(spec)?;
            let mut next = self.recording_original(&snapshot, None, &key);
            next.virtual_display = Some(spec);
            return self.save(next);
        }

        let Some(target) =
            PlatformDisplayMode::matching_on_display(id, &current, width, height, hi_dpi)
        else {
            return Err(PlatformError::new("Unsupported display mode", 422));
        };
        if mode_id(&target) == mode_id(&current) {
            return Ok(());
        }
        // The physical change lasts for the login session, including restarts.
        let next = self.recording_original(
            &snapshot,
            Some(&PlatformDisplayMode::from_cg(&target)),
            &key,
        );
        self.save(next)?;
        PlatformDisplayMode::set(&target, id)
    }

    fn recording_original(
        &self,
        mode: &PlatformDisplayMode,
        applied: Option<&PlatformDisplayMode>,
        key: &str,
    ) -> DisplaySettings {
        let mut next = self.settings.clone();
        let mut originals = next.original_modes.take().unwrap_or_default();
        originals.entry(key.to_string()).or_insert(*mode);
        next.original_modes = Some(originals);
        if let Some(applied) = applied {
            let mut applied_map = next.applied_modes.take().unwrap_or_default();
            applied_map.insert(key.to_string(), *applied);
            next.applied_modes = Some(applied_map);
        }
        next
    }

    /// Puts physical displays back to their original modes, unless the user changed them since.
    pub fn restore_physical_modes(&mut self) {
        let Some(originals) = self.settings.original_modes.as_ref() else {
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
                if Some(id) != self.virtual_display_id() {
                    let _ = self.restore_mode(id, true);
                }
            }
        }
    }

    /// Puts a display back to the mode it had before "match screen" and forgets the saved mode.
    pub fn restore_mode(
        &mut self,
        id: CGDirectDisplayID,
        only_if_unchanged: bool,
    ) -> Result<(), PlatformError> {
        let (Some(key), Some(current)) = (self.stable_id(id), CGDisplayCopyDisplayMode(id)) else {
            return Err(PlatformError::new("This display is unavailable.", 404));
        };
        let Some(original) = self
            .settings
            .original_modes
            .as_ref()
            .and_then(|m| m.get(&key))
            .copied()
        else {
            return Ok(());
        };
        let snapshot = PlatformDisplayMode::from_cg(&current);
        if only_if_unchanged {
            if let Some(applied) = self
                .settings
                .applied_modes
                .as_ref()
                .and_then(|m| m.get(&key))
            {
                if !applied.matches(&snapshot) {
                    let next = self.forgetting(&key);
                    return self.save(next);
                }
            }
        }
        let mut restored_virtual = None;
        if !original.matches(&snapshot) {
            if Some(id) == self.virtual_display_id() {
                let spec = VirtualSpec {
                    width: original.width,
                    height: original.height,
                    hi_dpi: original.pixel_width > original.width,
                };
                self.apply(spec)?;
                restored_virtual = Some(spec);
            } else {
                let Some(target) = original.restored(&PlatformDisplayMode::available(id)) else {
                    return Err(PlatformError::new(
                        "This display no longer offers its original mode.",
                        422,
                    ));
                };
                PlatformDisplayMode::set(&target, id)?;
            }
        }
        let mut next = self.forgetting(&key);
        if let Some(spec) = restored_virtual {
            next.virtual_display = Some(spec);
        }
        self.save(next)
    }

    fn forgetting(&self, key: &str) -> DisplaySettings {
        let mut next = self.settings.clone();
        if let Some(m) = next.original_modes.as_mut() {
            m.remove(key);
        }
        if let Some(m) = next.applied_modes.as_mut() {
            m.remove(key);
        }
        next
    }

    /// Row of one display; `name` overrides the screen's localized name.
    pub fn row(&self, id: CGDirectDisplayID, name: Option<&str>) -> Option<DisplayRow> {
        let key = self.stable_id(id)?;
        let mode = CGDisplayCopyDisplayMode(id)?;
        let is_virtual = Some(id) == self.virtual_display_id();
        let name = match name {
            Some(n) => Some(n.to_string()),
            None => NSScreen::screens(self.mtm)
                .iter()
                .find(|s| platform_display_id(s) == Some(id))
                .map(|s| s.localizedName().to_string()),
        };
        let swap = PlatformDisplayMode::swaps_axes(id, &mode);
        let m = PlatformDisplayMode::from_cg(&mode);
        let can_restore = self
            .settings
            .original_modes
            .as_ref()
            .and_then(|o| o.get(&key))
            .map(|o| !o.matches(&m))
            .unwrap_or(false);
        Some(DisplayRow {
            id: key,
            name: name.unwrap_or_else(|| {
                if is_virtual {
                    format!("{APP_NAME} Display")
                } else {
                    "Display".to_string()
                }
            }),
            width: if swap { m.height } else { m.width },
            height: if swap { m.width } else { m.height },
            pixel_width: if swap { m.pixel_height } else { m.pixel_width },
            pixel_height: if swap { m.pixel_width } else { m.pixel_height },
            refresh_rate: m.refresh_rate,
            primary: id == CGMainDisplayID(),
            is_virtual,
            can_restore,
            modes: if is_virtual {
                None
            } else {
                Some(PlatformDisplayMode::compatible_modes_on_display(id, &mode))
            },
        })
    }

    /// Rows of all screens, plus the virtual display when AppKit does not list it yet.
    pub fn list(&self) -> Vec<DisplayRow> {
        let mut rows: Vec<DisplayRow> = NSScreen::screens(self.mtm)
            .iter()
            .filter_map(|screen| {
                platform_display_id(&screen)
                    .and_then(|id| self.row(id, Some(&screen.localizedName().to_string())))
            })
            .collect();
        if let Some(id) = self.virtual_display_id() {
            if !rows.iter().any(|r| r.is_virtual) {
                if let Some(pending) = self.row(id, None) {
                    rows.push(pending);
                }
            }
        }
        rows
    }
}
