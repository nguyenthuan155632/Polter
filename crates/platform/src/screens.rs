//! Display rows, "match screen" and mode restore on Linux and Windows. Display ids are the
//! output ids of `polter-desktop`; the stable API id is that number in hex. Modes can be
//! switched on X11 (RandR), wlroots compositors with output management, and Windows. On Linux
//! the virtual display the user adds and the room display of a shared window are made by the
//! display server (see `virtual_display`); Windows has neither.

#[cfg(target_os = "linux")]
use polter_desktop::VirtualSlot;
use polter_desktop::{Desktop, ModeList, Output, OutputMode};

use crate::mode::{ModeChoice, ScreenMode};
use crate::settings::{
    DisplayRow, DisplaySettings, DisplaySettingsStore, VirtualSize, VIRTUAL_DISPLAY_KEY,
};
#[cfg(target_os = "linux")]
use crate::virtual_display::VirtualMonitor;
use crate::SystemError;

/// Display identifier: the output id of `polter-desktop` (named as on macOS).
pub type CGDirectDisplayID = u32;

fn outputs() -> Vec<Output> {
    polter_desktop::outputs().unwrap_or_default()
}

/// Ids of the connected outputs.
pub fn connected_screens() -> Vec<CGDirectDisplayID> {
    outputs().iter().map(|o| o.id).collect()
}

/// Ids of the connected outputs, primary first.
pub fn screen_display_ids() -> Vec<CGDirectDisplayID> {
    let mut list = outputs();
    list.sort_by_key(|o| !o.primary);
    list.iter().map(|o| o.id).collect()
}

/// Stable API id of an output.
fn stable_key(id: CGDirectDisplayID) -> String {
    format!("{id:08x}")
}

/// One output with its desktop, its modes as snapshots and the current one.
struct Panel {
    desktop: Desktop,
    output: Output,
    list: ModeList,
    modes: Vec<ScreenMode>,
    current: ScreenMode,
}

/// Refuses virtual display sizes outside 1 to [`crate::LARGEST_PIXELS`] per side.
#[cfg(target_os = "linux")]
fn check_virtual_size(spec: &VirtualSize) -> Result<(), SystemError> {
    let limit = i64::from(crate::LARGEST_PIXELS) / if spec.retina { 2 } else { 1 };
    if (1..=limit).contains(&spec.width) && (1..=limit).contains(&spec.height) {
        Ok(())
    } else {
        Err(SystemError::new(
            format!("Display dimensions must be between 1 and {limit} pixels per side."),
            400,
        ))
    }
}

impl Panel {
    fn find(id: CGDirectDisplayID) -> Option<Panel> {
        let desktop = polter_desktop::detect();
        let output = polter_desktop::outputs_of(&desktop)
            .ok()?
            .into_iter()
            .find(|o| o.id == id)?;
        let list = polter_desktop::mode_list(&desktop, id).ok()?;
        // Pixels per point: 1 on X11, the output scale on Wayland and Windows.
        let (pw, lw) = if list.quarter_turn {
            (output.pixel_height, output.height)
        } else {
            (output.pixel_width, output.width)
        };
        let scale = if lw > 0 && pw > lw {
            f64::from(pw) / f64::from(lw)
        } else {
            1.0
        };
        let snapshot = |m: &OutputMode| {
            let mut s = ScreenMode::new(
                (f64::from(m.width) / scale).round() as i64,
                (f64::from(m.height) / scale).round() as i64,
                i64::from(m.width),
                i64::from(m.height),
                f64::from(m.refresh_mhz) / 1000.0,
            );
            s.id = m.id as i32;
            s
        };
        let modes: Vec<ScreenMode> = list.modes.iter().map(snapshot).collect();
        let current = list
            .modes
            .iter()
            .find(|m| m.current)
            .map(snapshot)
            .unwrap_or_else(|| {
                let (w, h) = if list.quarter_turn {
                    (output.pixel_height, output.pixel_width)
                } else {
                    (output.pixel_width, output.pixel_height)
                };
                snapshot(&OutputMode {
                    id: 0,
                    width: w,
                    height: h,
                    refresh_mhz: output.refresh_mhz,
                    current: true,
                    preferred: false,
                })
            });
        Some(Panel {
            desktop,
            output,
            list,
            modes,
            current,
        })
    }

    fn candidates(&self) -> Vec<(ScreenMode, bool)> {
        self.modes.iter().map(|m| (*m, true)).collect()
    }

    fn set(&self, mode: &ScreenMode) -> Result<(), SystemError> {
        if !self.list.can_switch {
            return Err(SystemError::new(
                "This desktop does not let other programs change display modes.",
                501,
            ));
        }
        polter_desktop::set_mode(&self.desktop, self.output.id, mode.id as u32)
            .map_err(SystemError::internal)
    }
}

/// Displays service: list rows, mode matching and restore, and on Linux the virtual displays.
pub struct ScreenSet<S: DisplaySettingsStore> {
    store: S,
    settings: DisplaySettings,
    /// The virtual display the user added.
    #[cfg(target_os = "linux")]
    monitor: Option<VirtualMonitor>,
    /// The room display of a shared window, and its size.
    #[cfg(target_os = "linux")]
    room: Option<(VirtualMonitor, VirtualSize)>,
}

impl<S: DisplaySettingsStore> ScreenSet<S> {
    /// Creates the service; settings are read only by [`Self::revive_virtual`]. On Linux the
    /// virtual display a run before this one left behind is taken over, and its room display
    /// removed.
    pub fn new(store: S) -> Self {
        Self {
            store,
            settings: DisplaySettings::default(),
            #[cfg(target_os = "linux")]
            monitor: VirtualMonitor::adopt(VirtualSlot::Display),
            #[cfg(target_os = "linux")]
            room: {
                drop(VirtualMonitor::adopt(VirtualSlot::Room));
                None
            },
        }
    }

    /// Settings as last loaded or saved.
    pub fn settings(&self) -> &DisplaySettings {
        &self.settings
    }

    /// Display id of the virtual display the user added, if any.
    #[cfg(target_os = "linux")]
    pub fn virtual_screen_id(&self) -> Option<CGDirectDisplayID> {
        self.monitor.as_ref().map(VirtualMonitor::display_id)
    }

    /// Always `None`: there is no virtual display here.
    #[cfg(not(target_os = "linux"))]
    pub fn virtual_screen_id(&self) -> Option<CGDirectDisplayID> {
        None
    }

    /// Display id of the room display made for a shared window, if any.
    #[cfg(target_os = "linux")]
    pub fn room_screen_id(&self) -> Option<CGDirectDisplayID> {
        self.room.as_ref().map(|(m, _)| m.display_id())
    }

    /// Makes the room display, or grows it, to at least `side` x `side` points (HiDPI when
    /// `retina`); its id. It is never saved, and the user's virtual display is never touched.
    #[cfg(target_os = "linux")]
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
        check_virtual_size(&spec)?;
        let (w, h) = (spec.width as usize, spec.height as usize);
        let monitor = match self.room.take() {
            Some((mut monitor, size)) => match monitor.configure(w, h, retina) {
                Ok(_) => monitor,
                Err(e) => {
                    self.room = Some((monitor, size));
                    return Err(SystemError::new(e.to_string(), e.status()));
                }
            },
            None => VirtualMonitor::open(VirtualSlot::Room, w, h, retina)
                .map_err(|e| SystemError::new(e.to_string(), e.status()))?,
        };
        let id = monitor.display_id();
        self.room = Some((monitor, spec));
        Ok(id)
    }

    /// Removes the room display; the window manager moves any window still on it.
    #[cfg(target_os = "linux")]
    pub fn drop_room(&mut self) {
        if let Some((monitor, _)) = self.room.take() {
            let _ = monitor.close();
        }
    }

    /// Loads the settings and makes the saved virtual display again, if any.
    #[cfg(target_os = "linux")]
    pub fn revive_virtual(&mut self) -> Result<(), SystemError> {
        if let Some(settings) = self.store.load()? {
            self.settings = settings;
        }
        match self.settings.virtual_size {
            Some(spec) => self.apply_virtual(spec),
            None => Ok(()),
        }
    }

    /// Loads the settings. A saved virtual display is kept in them but cannot be created.
    #[cfg(not(target_os = "linux"))]
    pub fn revive_virtual(&mut self) -> Result<(), SystemError> {
        if let Some(settings) = self.store.load()? {
            self.settings = settings;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn apply_virtual(&mut self, spec: VirtualSize) -> Result<(), SystemError> {
        check_virtual_size(&spec)?;
        let (w, h) = (spec.width as usize, spec.height as usize);
        let failed = |e: crate::VirtualMonitorError| SystemError::new(e.to_string(), e.status());
        match self.monitor.as_mut() {
            Some(monitor) => {
                monitor.configure(w, h, spec.retina).map_err(failed)?;
            }
            None => {
                let monitor = VirtualMonitor::open(VirtualSlot::Display, w, h, spec.retina)
                    .map_err(failed)?;
                self.monitor = Some(monitor);
            }
        }
        Ok(())
    }

    /// Creates or resizes the virtual display and saves it for the next launch.
    #[cfg(target_os = "linux")]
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
        self.apply_virtual(spec)?;
        let mut next = self.settings.forgetting(VIRTUAL_DISPLAY_KEY);
        next.virtual_size = Some(spec);
        self.save(next)
    }

    /// Removes the virtual display and forgets it.
    #[cfg(target_os = "linux")]
    pub fn drop_virtual(&mut self) -> Result<(), SystemError> {
        let mut next = self.settings.forgetting(VIRTUAL_DISPLAY_KEY);
        next.virtual_size = None::<VirtualSize>;
        self.save(next)?;
        match self.monitor.take() {
            Some(monitor) => monitor
                .close()
                .map_err(|e| SystemError::new(e.to_string(), e.status())),
            None => Ok(()),
        }
    }

    /// Fails: virtual displays are not available on this system.
    #[cfg(not(target_os = "linux"))]
    pub fn ensure_virtual(
        &mut self,
        _width: i64,
        _height: i64,
        _retina: bool,
    ) -> Result<(), SystemError> {
        Err(SystemError::new(
            format!(
                "Virtual displays are not available on {}.",
                crate::virtual_none::SYSTEM_NAME
            ),
            501,
        ))
    }

    /// Forgets a saved virtual display.
    #[cfg(not(target_os = "linux"))]
    pub fn drop_virtual(&mut self) -> Result<(), SystemError> {
        let mut next = self.settings.forgetting(VIRTUAL_DISPLAY_KEY);
        next.virtual_size = None::<VirtualSize>;
        self.save(next)
    }

    fn save(&mut self, next: DisplaySettings) -> Result<(), SystemError> {
        self.store.save(&next)?;
        self.settings = next;
        Ok(())
    }

    /// Display id for an API id: `main`, `virtual` or a stable id. The room display is not one
    /// a viewer picks.
    pub fn resolve(&self, id: &str) -> Option<CGDirectDisplayID> {
        let list = outputs();
        if id == "main" {
            return list
                .iter()
                .find(|o| o.primary)
                .or(list.first())
                .map(|o| o.id);
        }
        if id == VIRTUAL_DISPLAY_KEY {
            return self
                .virtual_screen_id()
                .filter(|v| list.iter().any(|o| o.id == *v));
        }
        list.iter()
            .map(|o| o.id)
            .filter(|&o| !self.is_virtual(o))
            .find(|&o| stable_key(o) == id)
    }

    /// Whether `id` is one of the virtual displays made here.
    fn is_virtual(&self, id: CGDirectDisplayID) -> bool {
        #[cfg(target_os = "linux")]
        if Some(id) == self.room_screen_id() {
            return true;
        }
        Some(id) == self.virtual_screen_id()
    }

    /// "Match screen": switches a display to the viewer's size and density.
    pub fn match_mode(
        &mut self,
        id: CGDirectDisplayID,
        width: i64,
        height: i64,
        retina: bool,
    ) -> Result<(), SystemError> {
        #[cfg(target_os = "linux")]
        if Some(id) == self.virtual_screen_id() {
            // The virtual display has no modes: it is made again at the size asked for.
            return self.ensure_virtual(width, height, retina);
        }
        let Some(panel) = Panel::find(id) else {
            return Err(SystemError::new("That display is not available.", 404));
        };
        if width <= 0 || height <= 0 {
            return Err(SystemError::new(
                "Width and height must be greater than zero.",
                400,
            ));
        }
        let choice = ScreenMode::matching_choice(
            &panel.current,
            &panel.candidates(),
            width,
            height,
            retina,
            panel.list.quarter_turn,
        );
        let target = match choice {
            None => return Err(SystemError::new("No matching display mode", 422)),
            Some(ModeChoice::Current) => return Ok(()),
            Some(ModeChoice::Candidate(i)) => panel.modes[i],
        };
        if target.id == panel.current.id {
            return Ok(());
        }
        if !panel.list.can_switch {
            return panel.set(&target);
        }
        let key = stable_key(id);
        let next = self
            .settings
            .remembering(&panel.current, Some(&target), &key);
        self.save(next)?;
        panel.set(&target)
    }

    /// Puts displays back to their original modes, unless the user changed them since.
    pub fn revert_physical(&mut self) {
        let Some(originals) = self.settings.modes_before.as_ref() else {
            return;
        };
        let keys: Vec<String> = originals
            .keys()
            .filter(|k| k.as_str() != VIRTUAL_DISPLAY_KEY)
            .cloned()
            .collect();
        for key in keys {
            if let Some(id) = self.resolve(&key) {
                let _ = self.undo_mode(id, true);
            }
        }
    }

    /// Puts a display back to the mode it had before "match screen" and forgets the saved mode.
    pub fn undo_mode(
        &mut self,
        id: CGDirectDisplayID,
        unless_changed: bool,
    ) -> Result<(), SystemError> {
        let Some(panel) = Panel::find(id) else {
            return Err(SystemError::new("That display is not available.", 404));
        };
        let key = stable_key(id);
        let Some(original) = self
            .settings
            .modes_before
            .as_ref()
            .and_then(|m| m.get(&key))
            .copied()
        else {
            return Ok(());
        };
        if unless_changed {
            if let Some(applied) = self.settings.modes_set.as_ref().and_then(|m| m.get(&key)) {
                if !applied.matches(&panel.current) {
                    let next = self.settings.forgetting(&key);
                    return self.save(next);
                }
            }
        }
        if !original.matches(&panel.current) {
            let Some(i) = original.restored_index(&panel.modes) else {
                return Err(SystemError::new(
                    "The display no longer offers its original mode.",
                    422,
                ));
            };
            panel.set(&panel.modes[i])?;
        }
        let next = self.settings.forgetting(&key);
        self.save(next)
    }

    /// Row of one display; `name` overrides the connector name.
    pub fn row(&self, id: CGDirectDisplayID, name: Option<&str>) -> Option<DisplayRow> {
        if self.is_virtual(id) {
            return self.virtual_row(id, name);
        }
        let panel = Panel::find(id)?;
        let key = stable_key(id);
        let m = panel.current;
        let swap = panel.list.quarter_turn;
        let restorable = self
            .settings
            .modes_before
            .as_ref()
            .and_then(|o| o.get(&key))
            .map(|o| !o.matches(&m))
            .unwrap_or(false);
        let o = &panel.output;
        Some(DisplayRow {
            id: key,
            name: name.map(str::to_string).unwrap_or_else(|| o.name.clone()),
            width: i64::from(o.width),
            height: i64::from(o.height),
            native_width: i64::from(o.pixel_width),
            native_height: i64::from(o.pixel_height),
            hz: m.hz,
            primary: o.primary,
            synthetic: false,
            restorable,
            // No modes where the desktop cannot switch them: the viewer then hides its mode
            // controls for this display.
            modes: Some(if panel.list.can_switch {
                ScreenMode::matching_modes(&m, &panel.candidates(), swap)
            } else {
                Vec::new()
            }),
        })
    }

    /// Row of a virtual display: no modes (it is resized instead) and the API id `virtual` for
    /// the user's.
    fn virtual_row(&self, id: CGDirectDisplayID, name: Option<&str>) -> Option<DisplayRow> {
        let o = outputs().into_iter().find(|o| o.id == id)?;
        let user = Some(id) == self.virtual_screen_id();
        Some(DisplayRow {
            id: if user {
                VIRTUAL_DISPLAY_KEY.to_string()
            } else {
                stable_key(id)
            },
            name: name.map(str::to_string).unwrap_or_else(|| {
                format!(
                    "{} {}",
                    polter_brand::APP_NAME,
                    if user { "Display" } else { "Window Room" }
                )
            }),
            width: i64::from(o.width),
            height: i64::from(o.height),
            native_width: i64::from(o.pixel_width),
            native_height: i64::from(o.pixel_height),
            hz: f64::from(o.refresh_mhz) / 1000.0,
            primary: o.primary,
            synthetic: true,
            restorable: false,
            modes: None,
        })
    }

    /// Rows of all outputs, primary first. The room display is not one a viewer picks: it is
    /// left out.
    pub fn list(&self) -> Vec<DisplayRow> {
        #[cfg(target_os = "linux")]
        let room = self.room_screen_id();
        #[cfg(not(target_os = "linux"))]
        let room = None;
        screen_display_ids()
            .into_iter()
            .filter(|&id| Some(id) != room)
            .filter_map(|id| self.row(id, None))
            .collect()
    }
}
