//! Entry point of the host app, its CLI and, on macOS, the privileged input daemon.
#![deny(unsafe_op_in_unsafe_fn)]

use polter_app::cli;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // The guard that lights the X11 displays up again if the host dies while they are dark.
    #[cfg(target_os = "linux")]
    if args.get(1).map(String::as_str) == Some(polter_platform::GAMMA_GUARD_FLAG) {
        std::process::exit(polter_platform::run_gamma_guard());
    }
    #[cfg(target_os = "macos")]
    if args.iter().any(|a| a == "--daemon") {
        polter_input::run_daemon();
    }
    if cli::is_command(&args) {
        let code = cli::Cli::live().run(&args);
        std::process::exit(code);
    }
    #[cfg(target_os = "macos")]
    {
        if args.len() == 1 {
            cli::raise_running_copy();
        }
        polter_app::app::run(args);
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    std::process::exit(polter_app::linux::run(args));
}
