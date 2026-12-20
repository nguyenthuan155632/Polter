//! Hyprland's IPC socket (`$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`,
//! `/tmp/hypr/…` before Hyprland 0.40): one request per connection, the reply read to its end.
//! `j/` asks for JSON.
//!
//! Hyprland 0.55 brought a Lua configuration, the only one from 0.57: under it `dispatch` takes
//! Lua (`hl.dsp.…`) and `keyword` is gone (`eval hl.…` instead). [`lua`] tells which one runs.
//!
//! Virtual displays are headless outputs made with `output create headless <name>`, sized with
//! a monitor rule (`keyword monitor <name>,<w>x<h>@60,auto,<scale>`, or `hl.monitor` under
//! Lua) and removed with `output remove <name>`. Each slot has a fixed output name, so a later
//! run finds and removes what a crashed one left behind without keeping notes.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use polter_json::Value;

use crate::{output_id, VirtualSlot};

/// Largest side of a virtual display in pixels.
const LARGEST_SIDE: u32 = 8192;
/// Largest reply read.
const LARGEST_REPLY: u64 = 16 << 20;

fn signature() -> Option<String> {
    std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .ok()
        .filter(|s| !s.is_empty() && !s.contains('/'))
}

/// The request socket of the Hyprland this process runs under.
fn socket() -> Option<PathBuf> {
    let signature = signature()?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let candidates = runtime
        .map(|r| r.join("hypr"))
        .into_iter()
        .chain(std::iter::once(PathBuf::from("/tmp/hypr")));
    candidates
        .map(|dir| dir.join(&signature).join(".socket.sock"))
        .find(|path| path.exists())
}

/// One request and its whole reply.
pub(crate) fn request(command: &str) -> Result<String, String> {
    let path = socket().ok_or("HYPRLAND_INSTANCE_SIGNATURE does not name a running Hyprland.")?;
    let fail = |e: std::io::Error| format!("Hyprland IPC: {e}");
    let mut stream = UnixStream::connect(&path).map_err(fail)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(fail)?;
    stream.write_all(command.as_bytes()).map_err(fail)?;
    let mut reply = Vec::new();
    stream
        .take(LARGEST_REPLY)
        .read_to_end(&mut reply)
        .map_err(fail)?;
    Ok(String::from_utf8_lossy(&reply).into_owned())
}

/// A `j/` request's reply.
pub(crate) fn json(command: &str) -> Result<Value, String> {
    let reply = request(&format!("j/{command}"))?;
    polter_json::parse(reply.as_bytes()).map_err(|_| format!("Hyprland: {}", reply.trim()))
}

/// Whether a command's reply says it was done.
pub(crate) fn command_error(reply: &str) -> Option<String> {
    let reply = reply.trim();
    match reply {
        "ok" => None,
        "" => Some("Hyprland sent no reply.".into()),
        e => Some(format!("Hyprland: {e}")),
    }
}

/// Runs a command (`dispatch …`, `keyword …`, `output …`).
pub(crate) fn run(command: &str) -> Result<(), String> {
    match command_error(&request(command)?) {
        None => Ok(()),
        Some(e) => Err(e),
    }
}

/// Whether Hyprland runs with its Lua configuration: `eval` answers.
pub(crate) fn lua() -> bool {
    request("eval return true").is_ok_and(|r| command_error(&r).is_none())
}

/// Whether this process runs under a Hyprland that answers.
pub(crate) fn running() -> bool {
    socket().is_some()
        && json("version").is_ok_and(|v| v.as_object().is_some_and(|o| o.contains_key("tag")))
}

/// The output name of a slot.
pub(crate) fn slot_output(slot: VirtualSlot) -> String {
    format!(
        "{}-{}",
        polter_brand::CONFIG_DIR_NAME.to_ascii_uppercase(),
        slot.key().to_ascii_uppercase()
    )
}

/// Names of every monitor, enabled or not, with whether it is enabled.
pub(crate) fn monitor_names(reply: &Value) -> Vec<(String, bool)> {
    reply
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|m| {
                    let m = m.as_object()?;
                    Some((
                        m.str("name")?.to_string(),
                        !m.bool("disabled").unwrap_or(false),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn monitors() -> Result<Vec<(String, bool)>, String> {
    Ok(monitor_names(&json("monitors all")?))
}

/// The monitor rule that gives a headless output its size: twice the pixels and scale 2 for
/// HiDPI.
pub(crate) fn mode_command(name: &str, width: u32, height: u32, hidpi: bool, lua: bool) -> String {
    let scale = if hidpi { 2 } else { 1 };
    let (w, h) = (width * scale, height * scale);
    match lua {
        true => format!(
            "eval hl.monitor({{output = \"{name}\", mode = \"{w}x{h}@60\", position = \"auto\", scale = \"{scale}\"}})"
        ),
        false => format!("keyword monitor {name},{w}x{h}@60,auto,{scale}"),
    }
}

pub(crate) fn offered() -> bool {
    running()
}

pub(crate) fn find(slot: VirtualSlot) -> Option<u32> {
    let name = slot_output(slot);
    monitors()
        .ok()?
        .iter()
        .any(|(n, enabled)| *n == name && *enabled)
        .then(|| output_id(&name))
}

pub(crate) fn add(slot: VirtualSlot, width: u32, height: u32, hidpi: bool) -> Result<u32, String> {
    let factor = if hidpi { 2 } else { 1 };
    if !(1..=LARGEST_SIDE / factor).contains(&width)
        || !(1..=LARGEST_SIDE / factor).contains(&height)
    {
        return Err(format!(
            "Display dimensions must be between 1 and {} points per side.",
            LARGEST_SIDE / factor
        ));
    }
    let name = slot_output(slot);
    // The size first, so the output is made at it rather than at Hyprland's default.
    run(&mode_command(&name, width, height, hidpi, lua()))?;
    if !monitors()?.iter().any(|(n, _)| *n == name) {
        run(&format!("output create headless {name}"))?;
        if !monitors()?.iter().any(|(n, _)| *n == name) {
            return Err("Hyprland made no new output.".into());
        }
    }
    Ok(output_id(&name))
}

pub(crate) fn remove(slot: VirtualSlot) -> Result<(), String> {
    let name = slot_output(slot);
    if monitors()?.iter().any(|(n, _)| *n == name) {
        run(&format!("output remove {name}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_say_whether_a_command_was_done() {
        assert_eq!(command_error("ok"), None);
        assert_eq!(command_error("ok\n"), None);
        assert_eq!(
            command_error("Invalid dispatcher").as_deref(),
            Some("Hyprland: Invalid dispatcher")
        );
        assert!(command_error("").is_some());
    }

    #[test]
    fn monitor_lists_give_names_and_state() {
        let reply = polter_json::parse(
            br#"[{"name": "HEADLESS-1", "disabled": false}, {"name": "POLTER-ROOM", "disabled": true}, {}]"#,
        )
        .unwrap();
        assert_eq!(
            monitor_names(&reply),
            vec![("HEADLESS-1".into(), true), ("POLTER-ROOM".into(), false)]
        );
    }

    #[test]
    fn slots_have_fixed_output_names() {
        assert_eq!(slot_output(VirtualSlot::Display), "POLTER-DISPLAY");
        assert_eq!(slot_output(VirtualSlot::Room), "POLTER-ROOM");
    }

    #[test]
    fn hidpi_outputs_have_twice_the_pixels() {
        assert_eq!(
            mode_command("POLTER-ROOM", 400, 800, true, false),
            "keyword monitor POLTER-ROOM,800x1600@60,auto,2"
        );
        assert_eq!(
            mode_command("POLTER-DISPLAY", 1280, 720, false, false),
            "keyword monitor POLTER-DISPLAY,1280x720@60,auto,1"
        );
        assert_eq!(
            mode_command("POLTER-ROOM", 400, 800, true, true),
            r#"eval hl.monitor({output = "POLTER-ROOM", mode = "800x1600@60", position = "auto", scale = "2"})"#
        );
    }
}
