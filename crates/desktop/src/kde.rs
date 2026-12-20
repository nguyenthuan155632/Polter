//! Display modes on KDE Plasma (Wayland), through `kscreen-doctor`: `kscreen-doctor -j` lists the
//! outputs and their modes, `kscreen-doctor output.<name>.mode.<id>` switches one. KWin applies
//! the change at once and keeps it; the host puts the old mode back when the viewer leaves.

use std::process::Command;

use polter_json::Value;

use crate::{output_id, ModeList, OutputMode};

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
}
