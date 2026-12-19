//! Display list rows, "match screen", mode restore, the persistent virtual display and the
//! passing one that gives a shared window more room than its own display has.

use std::collections::HashMap;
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
use crate::mode::ScreenMode;
use crate::settings::{
    DisplayRow, DisplaySettings, DisplaySettingsStore, VirtualSize, VIRTUAL_DISPLAY_KEY,
};
use crate::virtual_monitor::VirtualMonitor;
use crate::SystemError;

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

/// Serial number of the room display (the user's virtual display has 1).
const ROOM_SERIAL: u32 = 2;

/// One of the two virtual displays: the user's, or the room display made for a shared window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    User,
    Room,
}

/// Displays service: list rows, mode matching and restore, and the virtual display.
pub struct ScreenSet<S: DisplaySettingsStore> {
    mtm: MainThreadMarker,
    store: S,
    monitor: Option<VirtualMonitor>,
    /// The room display and its size: never saved, never listed, never the user's.
    room: Option<(VirtualMonitor, VirtualSize)>,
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
            room: None,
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

    /// Display id of the room display, if one exists.
    pub fn room_screen_id(&self) -> Option<CGDirectDisplayID> {
        self.room.as_ref().map(|(monitor, _)| monitor.display_id())
    }

    fn slot(&self, slot: Slot) -> Option<&VirtualMonitor> {
        match slot {
            Slot::User => self.monitor.as_ref(),
            Slot::Room => self.room.as_ref().map(|(monitor, _)| monitor),
        }
    }

    /// Makes the room display, or grows it, to at least `side` x `side` points (HiDPI when
    /// `retina`); its id. It is never saved, so it does not come back at the next launch, and
    /// the user's virtual display is never touched. A display that fails to configure is
    /// removed again.
    pub fn ensure_room(
        &mut self,
        side: i64,
        retina: bool,
    ) -> Result<CGDirectDisplayID, SystemError> {
        let spec = match &self.room {
            Some((monitor, size)) if size.retina == retina => {
                if size.width >= side && size.height >= side {
                    return Ok(monitor.display_id());
                }
                VirtualSize {
                    width: side.max(size.width),
                    height: side.max(size.height),
                    retina,
                }
            }
            _ => VirtualSize {
                width: side,
                height: side,
                retina,
            },
        };
        let prepared = self.stage(spec, Slot::Room)?;
        self.virtual_in_progress = true;
        let result = self.apply_prepared(spec, &prepared, Slot::Room);
        self.virtual_in_progress = false;
        // A display made just now goes away with `prepared` when it failed.
        result?;
        match prepared.created_screen {
            Some(monitor) => self.room = Some((monitor, spec)),
            None => {
                if let Some((_, size)) = self.room.as_mut() {
                    *size = spec;
                }
            }
        }
        self.room_screen_id().ok_or_else(|| {
            SystemError::internal("macOS refused the requested virtual display mode.")
        })
    }

    /// Removes the room display; macOS moves any window still on it to another display.
    pub fn drop_room(&mut self) {
        if !self.virtual_in_progress {
            self.room = None;
        }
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

    fn stage(&self, spec: VirtualSize, slot: Slot) -> Result<Prepared, SystemError> {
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
        let virtual_id = self.slot(slot).map(VirtualMonitor::display_id);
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
        let created_screen = match (self.slot(slot), slot) {
            (Some(_), _) => None,
            (None, Slot::User) => Some(
                VirtualMonitor::new(&format!("{APP_NAME} Display")).map_err(|_| unavailable())?,
            ),
            (None, Slot::Room) => Some(
                VirtualMonitor::numbered(&format!("{APP_NAME} Window Room"), ROOM_SERIAL)
                    .map_err(|_| unavailable())?,
            ),
        };
        let display = created_screen
            .as_ref()
            .or(self.slot(slot))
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
        let prepared = self.stage(spec, Slot::User)?;
        self.virtual_in_progress = true;
        let result = self.apply_prepared(spec, &prepared, Slot::User);
        self.virtual_in_progress = false;
        result?;
        if let Some(display) = prepared.created_screen {
            self.monitor = Some(display);
        }
        Ok(())
    }

    fn apply_prepared(
        &self,
        spec: VirtualSize,
        prepared: &Prepared,
        slot: Slot,
    ) -> Result<(), SystemError> {
        let display = prepared
            .created_screen
            .as_ref()
            .or(self.slot(slot))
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
            .filter(|&d| Some(d) != self.room_screen_id())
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
        self.settings.remembering(mode, applied, key)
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
        self.settings.forgetting(key)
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

    /// Rows of all screens, plus the virtual display when AppKit does not list it yet. The room
    /// display is not one a viewer picks: it is left out.
    pub fn list(&self) -> Vec<DisplayRow> {
        let room = self.room_screen_id();
        let mut rows: Vec<DisplayRow> = NSScreen::screens(self.mtm)
            .iter()
            .filter_map(|screen| {
                native_screen_id(&screen)
                    .filter(|&id| Some(id) != room)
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
