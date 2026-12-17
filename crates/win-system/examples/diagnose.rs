//! Prints what the Windows host sees: DPI awareness, monitors, input blocking, interfaces,
//! Tailscale, settings location and the firewall rule. Also a stand-in program for checking
//! the packaging (icon, version information, manifest) before the app builds on Windows.

#[cfg(target_os = "windows")]
fn main() {
    use polter_win_system::{display, input, net, run, settings, tailscale};
    use windows_sys::Win32::UI::HiDpi::{
        GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext,
    };
    // SAFETY: plain queries of the calling thread's DPI awareness.
    let awareness = unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
    println!("dpi awareness: {awareness} (2 = per monitor)");
    for m in display::monitors() {
        println!(
            "monitor {} {} {:?} dpi {} primary {}",
            m.id, m.device, m.rect, m.dpi, m.primary
        );
    }
    println!("input blocked: {:?}", input::input_blocked());
    for i in net::interfaces() {
        println!("interface {} up {} v4 {:?}", i.friendly_name, i.up, i.v4);
    }
    println!("broadcast: {:?}", net::broadcast_targets());
    println!("tailscale: {:?}", tailscale::find());
    println!("settings: {}", settings::default_path().display());
    println!("starts at logon: {}", run::starts_at_logon());
    let exe = std::env::current_exe().unwrap_or_default();
    println!("{}", run::firewall_advice(&exe, polter_brand::DEFAULT_PORT));
}

#[cfg(not(target_os = "windows"))]
fn main() {}
