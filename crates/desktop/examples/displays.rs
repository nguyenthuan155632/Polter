//! Runs display steps in one process, for desktops whose virtual displays live only as long as
//! the process that made them (GNOME). One step per line on stdin:
//!
//! - `outputs`              print the outputs
//! - `modes ID|main`        print the modes of an output
//! - `mode ID|main INDEX`   switch an output to mode INDEX of its list
//! - `add W H [hidpi]`      make or resize the virtual display
//! - `remove`               remove the virtual display
//! - `sleep S`              wait S seconds
//! - `wait FILE`            wait until FILE exists (at most a minute)
//!
//! Usage: `displays < steps`

#[cfg(target_os = "linux")]
fn main() {
    use std::io::BufRead;
    use std::time::{Duration, Instant};

    use polter_desktop::VirtualSlot;

    let desktop = polter_desktop::detect();
    println!(
        "desktop: {} virtual: {} switchable: {}",
        desktop.label(),
        polter_desktop::virtual_offered(&desktop),
        polter_desktop::modes_switchable(&desktop)
    );
    let output = |which: &str| -> Option<u32> {
        let list = polter_desktop::outputs_of(&desktop).ok()?;
        if which == "main" {
            return list.iter().find(|o| o.primary).map(|o| o.id);
        }
        list.iter()
            .find(|o| o.name == which || format!("{:08x}", o.id) == which)
            .map(|o| o.id)
    };
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| words.get(i).and_then(|w| w.parse::<u32>().ok());
        match words.as_slice() {
            ["outputs"] => {
                for o in polter_desktop::outputs_of(&desktop).unwrap_or_default() {
                    println!(
                        "output {} id {:08x} at {},{} logical {}x{} pixels {}x{} primary {}",
                        o.name,
                        o.id,
                        o.x,
                        o.y,
                        o.width,
                        o.height,
                        o.pixel_width,
                        o.pixel_height,
                        o.primary
                    );
                }
                println!(
                    "virtual display: {:?}",
                    polter_desktop::virtual_output(&desktop, VirtualSlot::Display)
                        .map(|id| format!("{id:08x}"))
                );
            }
            ["modes", which] => match output(which) {
                Some(id) => match polter_desktop::mode_list(&desktop, id) {
                    Ok(list) => {
                        let modes: Vec<String> = list
                            .modes
                            .iter()
                            .map(|m| {
                                format!(
                                    "{}:{}x{}@{}{}",
                                    m.id,
                                    m.width,
                                    m.height,
                                    m.refresh_mhz,
                                    if m.current { "*" } else { "" }
                                )
                            })
                            .collect();
                        println!(
                            "modes {which}: {} can_switch {}",
                            modes.join(" "),
                            list.can_switch
                        );
                    }
                    Err(e) => println!("modes {which}: {e}"),
                },
                None => println!("modes {which}: no such output"),
            },
            ["mode", which, _] => match (output(which), num(2)) {
                (Some(id), Some(mode)) => println!(
                    "mode {which} {mode}: {:?}",
                    polter_desktop::set_mode(&desktop, id, mode)
                ),
                _ => println!("mode {which}: no such output"),
            },
            ["add", _, _, rest @ ..] => {
                let (w, h) = (num(1).unwrap_or(800), num(2).unwrap_or(600));
                let hidpi = rest.first() == Some(&"hidpi");
                println!(
                    "add {w}x{h} hidpi {hidpi}: {:?}",
                    polter_desktop::add_virtual(&desktop, VirtualSlot::Display, w, h, hidpi)
                        .map(|id| format!("{id:08x}"))
                );
            }
            ["remove"] => println!(
                "remove: {:?}",
                polter_desktop::remove_virtual(&desktop, VirtualSlot::Display)
            ),
            ["sleep", _] => std::thread::sleep(Duration::from_secs(num(1).unwrap_or(1).into())),
            ["wait", file] => {
                let started = Instant::now();
                while !std::path::Path::new(file).exists()
                    && started.elapsed() < Duration::from_secs(60)
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            [] => {}
            _ => println!("unknown step: {line}"),
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
