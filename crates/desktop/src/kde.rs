//! Display modes and virtual displays on KDE Plasma (Wayland). Modes go through
//! `kscreen-doctor`: `kscreen-doctor -j` lists the outputs and their modes,
//! `kscreen-doctor output.<name>.mode.<id>` switches one. KWin applies the change at once and
//! keeps it; the host puts the old mode back when the viewer leaves. Virtual displays are KWin
//! virtual outputs (`polter_portal::kwin`), made at any size without a question at the
//! computer; KWin cannot resize one, so a new size makes it again. They live as long as this
//! process.

use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};

use polter_json::Value;
use polter_portal::kwin::{self, VirtualOutput};

use crate::{output_id, ModeList, OutputMode, VirtualSlot};

const TOOL: &str = "kscreen-doctor";

/// KScreen rotations that turn the picture by a quarter (left, right).
const ROTATION_LEFT: i64 = 2;
const ROTATION_RIGHT: i64 = 8;

/// Whether `kscreen-doctor` is installed.
pub(crate) fn available() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|d| d.join(TOOL).is_file())
}

/// One output as `kscreen-doctor -j` describes it.
#[derive(Debug, Clone, PartialEq)]
struct Head {
    name: String,
    /// KScreen's mode ids, in list order.
    mode_ids: Vec<String>,
    list: ModeList,
}

fn run(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new(TOOL)
        .args(args)
        // Qt complains about a non-UTF-8 locale on stderr otherwise; the output is the same.
        .env("LC_ALL", "C.UTF-8")
        .output()
        .map_err(|e| format!("Cannot run {TOOL} to change display modes on KDE: {e}"))
}

fn heads() -> Result<Vec<Head>, String> {
    let out = run(&["-j"])?;
    let value = polter_json::parse(&out.stdout)
        .map_err(|e| format!("{TOOL} gave an unexpected answer: {e}"))?;
    Ok(parse(&value))
}

/// A KScreen id, which may come as text or as a number.
fn id_text(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::to_string)
        .or_else(|| v.as_i64().map(|n| n.to_string()))
}

fn parse(value: &Value) -> Vec<Head> {
    let Some(outputs) = value.as_object().and_then(|o| o.object_array("outputs")) else {
        return Vec::new();
    };
    outputs
        .iter()
        .filter(|o| o.bool("enabled").unwrap_or(false) && o.bool("connected").unwrap_or(true))
        .filter_map(|o| {
            let name = o.str("name")?.to_string();
            let current = o.get("currentModeId").and_then(id_text);
            let preferred = o.string_array("preferredModes").unwrap_or_default();
            let mut mode_ids = Vec::new();
            let mut modes = Vec::new();
            for m in o.object_array("modes").unwrap_or_default() {
                let id = m.get("id").and_then(id_text).unwrap_or_default();
                let size = m.object("size");
                let side = |k: &str| {
                    size.and_then(|s| s.int(k))
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(0)
                };
                let refresh = m.double("refreshRate").unwrap_or(0.0);
                modes.push(OutputMode {
                    id: modes.len() as u32,
                    width: side("width"),
                    height: side("height"),
                    refresh_mhz: (refresh * 1000.0).round().max(0.0) as u32,
                    current: current.as_deref() == Some(id.as_str()),
                    preferred: preferred.contains(&id),
                });
                mode_ids.push(id);
            }
            let rotation = o.int("rotation").unwrap_or(1);
            Some(Head {
                name,
                mode_ids,
                list: ModeList {
                    modes,
                    quarter_turn: rotation == ROTATION_LEFT || rotation == ROTATION_RIGHT,
                    can_switch: true,
                },
            })
        })
        .collect()
}

fn head(id: u32) -> Result<Head, String> {
    heads()?
        .into_iter()
        .find(|h| output_id(&h.name) == id)
        .ok_or_else(|| "That display is not available.".to_string())
}

/// Modes of output `id`; ids are list positions.
pub(crate) fn mode_list(id: u32) -> Result<ModeList, String> {
    head(id).map(|h| h.list)
}

/// Switches output `id` to mode `mode_id` of [`mode_list`], and checks that KWin took it.
pub(crate) fn set_mode(id: u32, mode_id: u32) -> Result<(), String> {
    let h = head(id)?;
    let kscreen_id = h
        .mode_ids
        .get(mode_id as usize)
        .ok_or("The display does not offer that mode.")?;
    let out = run(&[&format!("output.{}.mode.{kscreen_id}", h.name)])?;
    let taken = head(id)
        .ok()
        .and_then(|h| h.list.modes.get(mode_id as usize).map(|m| m.current))
        .unwrap_or(false);
    if taken {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    let why = why
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty() && !l.contains("locale"))
        .unwrap_or("the mode did not change");
    Err(format!(
        "KDE did not switch the display mode: {}",
        why.trim()
    ))
}

/// Largest side of a virtual display in pixels.
const LARGEST_SIDE: u32 = 8192;
/// How long KWin gets to apply a new scale.
const SCALE_SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

/// The virtual outputs made here, one per slot.
static SLOTS: Mutex<[Option<Arc<VirtualOutput>>; 2]> = Mutex::new([None, None]);

fn slots() -> MutexGuard<'static, [Option<Arc<VirtualOutput>>; 2]> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The live output of `slot`, forgetting one KWin ended.
fn live(
    slots: &mut [Option<Arc<VirtualOutput>>; 2],
    slot: VirtualSlot,
) -> &mut Option<Arc<VirtualOutput>> {
    let entry = &mut slots[match slot {
        VirtualSlot::Display => 0,
        VirtualSlot::Room => 1,
    }];
    if entry.as_ref().is_some_and(|o| o.is_closed()) {
        *entry = None;
    }
    entry
}

/// Whether KWin makes virtual outputs for this host; asked once.
pub(crate) fn virtual_offered() -> bool {
    static OFFERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFFERED.get_or_init(kwin::virtual_available)
}

/// Output id of the virtual output of `slot`, while it exists.
pub(crate) fn find_virtual(slot: VirtualSlot) -> Option<u32> {
    live(&mut slots(), slot)
        .as_ref()
        .map(|o| output_id(o.connector()))
}

/// What KWin is asked for: logical size and scale. With `hidpi` the output has scale 2, so
/// twice the pixels.
fn request(width: u32, height: u32, hidpi: bool) -> Result<(u32, u32, f64), String> {
    let factor = if hidpi { 2 } else { 1 };
    let fits = |v: u32| (1..=LARGEST_SIDE).contains(&v.saturating_mul(factor));
    if !fits(width) || !fits(height) {
        return Err(format!(
            "Display dimensions must be between 1 and {LARGEST_SIDE} pixels per side."
        ));
    }
    Ok((width, height, f64::from(factor)))
}

/// Makes the virtual output of `slot` at `width` x `height` logical pixels, or makes it again
/// at a new size; its output id.
pub(crate) fn add_virtual(
    slot: VirtualSlot,
    width: u32,
    height: u32,
    hidpi: bool,
) -> Result<u32, String> {
    let (w, h, scale) = request(width, height, hidpi)?;
    let mut slots = slots();
    let entry = live(&mut slots, slot);
    if let Some(o) = entry.as_ref() {
        if o.size() == (w, h) && o.scale() == scale {
            return Ok(output_id(o.connector()));
        }
    }
    if let Some(old) = entry.take() {
        old.close();
    }
    let name = format!("{}-{}", polter_brand::APP_NAME, slot.key());
    let open = |scale: f64| {
        VirtualOutput::open(&name, &slot.name(), w, h, scale).map_err(|e| e.to_string())
    };
    let mut output = open(scale)?;
    if !fit_scale(output.connector(), (w, h), scale) && scale > 1.0 {
        // Without the scale the display would be twice as large; make it at scale 1.
        output.close();
        output = open(1.0)?;
        fit_scale(output.connector(), (w, h), 1.0);
    }
    let id = output_id(output.connector());
    *entry = Some(output);
    Ok(id)
}

/// Logical size of the output on `connector`.
fn logical_size(connector: &str) -> Option<(u32, u32)> {
    crate::wayland::outputs()
        .ok()?
        .into_iter()
        .find(|o| o.name == connector)
        .map(|o| (o.width, o.height))
}

/// Gives the output on `connector` scale `scale` when KWin chose another (it picks its own for
/// a new output, or the one it remembers for that name); true once it is `size` logical pixels.
fn fit_scale(connector: &str, size: (u32, u32), scale: f64) -> bool {
    if logical_size(connector) == Some(size) {
        return true;
    }
    if !available() || run(&[&format!("output.{connector}.scale.{scale}")]).is_err() {
        return false;
    }
    let started = std::time::Instant::now();
    while started.elapsed() < SCALE_SETTLE {
        if logical_size(connector) == Some(size) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

/// Removes the virtual output of `slot`; nothing to do when there is none.
pub(crate) fn remove_virtual(slot: VirtualSlot) -> Result<(), String> {
    if let Some(o) = live(&mut slots(), slot).take() {
        o.close();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCTOR: &str = r#"{"features":255,"outputs":[
        {"connected":true,"currentModeId":"2","enabled":true,"id":1,
         "modes":[{"id":"1","name":"1920x1080@60","refreshRate":60,"size":{"height":1080,"width":1920}},
                  {"id":"2","name":"1280x800@59.91","refreshRate":59.91,"size":{"height":800,"width":1280}}],
         "name":"Virtual-0","preferredModes":["1"],"rotation":8,"scale":1},
        {"connected":true,"currentModeId":"1","enabled":false,"id":2,"modes":[],"name":"HDMI-A-1"}]}"#;

    #[test]
    fn doctor_json_lists_enabled_outputs_and_modes() {
        let heads = parse(&polter_json::parse(DOCTOR.as_bytes()).unwrap());
        assert_eq!(heads.len(), 1);
        let h = &heads[0];
        assert_eq!(h.name, "Virtual-0");
        assert_eq!(h.mode_ids, vec!["1".to_string(), "2".to_string()]);
        assert!(h.list.quarter_turn);
        let m = &h.list.modes;
        assert_eq!(
            (m[0].width, m[0].height, m[0].refresh_mhz),
            (1920, 1080, 60_000)
        );
        assert!(m[0].preferred && !m[0].current);
        assert_eq!((m[1].id, m[1].refresh_mhz, m[1].current), (1, 59_910, true));
    }

    #[test]
    fn virtual_requests_scale_and_stay_in_range() {
        assert_eq!(request(1170, 2532, false), Ok((1170, 2532, 1.0)));
        assert_eq!(request(1170, 2532, true), Ok((1170, 2532, 2.0)));
        assert!(request(0, 600, false).is_err());
        assert!(request(5000, 600, true).is_err());
        assert!(request(8192, 600, false).is_ok());
    }
}
