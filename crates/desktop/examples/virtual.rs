//! Makes, resizes and removes the virtual displays, then prints the outputs.
//! Usage: `virtual [add WIDTH HEIGHT [hidpi] | room WIDTH HEIGHT | remove | unroom]`.
fn main() {
    #[cfg(target_os = "linux")]
    {
        use polter_desktop::VirtualSlot;
        let args: Vec<String> = std::env::args().skip(1).collect();
        let desktop = polter_desktop::detect();
        println!(
            "desktop: {desktop:?} offered: {}",
            polter_desktop::virtual_offered(&desktop)
        );
        let size = |i: usize| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(800);
        let hidpi = args.get(3).is_some_and(|a| a == "hidpi");
        match args.first().map(String::as_str) {
            Some("add") => println!(
                "add: {:?}",
                polter_desktop::add_virtual(
                    &desktop,
                    VirtualSlot::Display,
                    size(1),
                    size(2),
                    hidpi
                )
            ),
            Some("room") => println!(
                "room: {:?}",
                polter_desktop::add_virtual(&desktop, VirtualSlot::Room, size(1), size(2), false)
            ),
            Some("remove") => println!(
                "remove: {:?}",
                polter_desktop::remove_virtual(&desktop, VirtualSlot::Display)
            ),
            Some("unroom") => println!(
                "unroom: {:?}",
                polter_desktop::remove_virtual(&desktop, VirtualSlot::Room)
            ),
            _ => {}
        }
        for slot in VirtualSlot::ALL {
            println!(
                "{}: {:?}",
                slot.name(),
                polter_desktop::virtual_output(&desktop, slot)
            );
        }
        for o in polter_desktop::outputs_of(&desktop).unwrap_or_default() {
            println!("{o:?}");
        }
    }
}
