//! Display rows, "match screen" and mode restore on Linux and Windows. Display ids are the
//! output ids of `polter-desktop`; the stable API id is that number in hex. Modes can be
//! switched on X11 (RandR) and Windows; Wayland desktops list their modes but do not let other
//! programs change them.

use polter_desktop::{Desktop, ModeList, Output, OutputMode};

use crate::mode::{ModeChoice, ScreenMode};
use crate::settings::{
    DisplayRow, DisplaySettings, DisplaySettingsStore, VirtualSize, VIRTUAL_DISPLAY_KEY,
};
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

/// Displays service: list rows, mode matching and restore. There is no virtual display.
pub struct ScreenSet<S: DisplaySettingsStore> {
    store: S,
    settings: DisplaySettings,
}

impl<S: DisplaySettingsStore> ScreenSet<S> {
    /// Creates the service; settings are read only by [`Self::revive_virtual`].
    pub fn new(store: S) -> Self {
        Self {
            store,
            settings: DisplaySettings::default(),
        }
    }

    /// Settings as last loaded or saved.
    pub fn settings(&self) -> &DisplaySettings {
        &self.settings
    }

    /// Always `None`: there is no virtual display here.
    pub fn virtual_screen_id(&self) -> Option<CGDirectDisplayID> {
        None
    }

    /// Loads the settings. A saved virtual display is kept in them but cannot be created.
    pub fn revive_virtual(&mut self) -> Result<(), SystemError> {
        if let Some(settings) = self.store.load()? {
            self.settings = settings;
        }
        Ok(())
    }

    /// Fails: virtual displays are not available on this system.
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

    /// Display id for an API id: `main` or a stable id.
    pub fn resolve(&self, id: &str) -> Option<CGDirectDisplayID> {
        let list = outputs();
        if id == "main" {
            return list
                .iter()
                .find(|o| o.primary)
                .or(list.first())
                .map(|o| o.id);
        }
        list.iter().map(|o| o.id).find(|&o| stable_key(o) == id)
    }

    /// "Match screen": switches a display to the viewer's size and density.
    pub fn match_mode(
        &mut self,
        id: CGDirectDisplayID,
        width: i64,
        height: i64,
        retina: bool,
    ) -> Result<(), SystemError> {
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

    /// Rows of all outputs, primary first.
    pub fn list(&self) -> Vec<DisplayRow> {
        screen_display_ids()
            .into_iter()
            .filter_map(|id| self.row(id, None))
            .collect()
    }
}
