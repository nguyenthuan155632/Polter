//! Prints the detected desktop and its outputs.
fn main() {
    #[cfg(target_os = "linux")]
    {
        let desktop = polter_desktop::detect();
        println!("desktop: {desktop:?}");
        match polter_desktop::outputs_of(&desktop) {
            Ok(list) => {
                for o in list {
                    println!("{o:?}");
                    match polter_desktop::mode_list(&desktop, o.id) {
                        Ok(m) => println!(
                            "  modes {:?} quarter_turn={} can_switch={}",
                            m.modes
                                .iter()
                                .map(|m| format!(
                                    "{}:{}x{}@{}{}",
                                    m.id,
                                    m.width,
                                    m.height,
                                    m.refresh_mhz,
                                    if m.current { "*" } else { "" }
                                ))
                                .collect::<Vec<_>>(),
                            m.quarter_turn,
                            m.can_switch
                        ),
                        Err(e) => println!("  modes error: {e}"),
                    }
                    if let Some(arg) = std::env::args().nth(1) {
                        if let Ok(mode) = arg.parse::<u32>() {
                            println!(
                                "  set_mode {mode}: {:?}",
                                polter_desktop::set_mode(&desktop, o.id, mode)
                            );
                        }
                    }
                }
            }
            Err(e) => println!("error: {e}"),
        }
    }
}
