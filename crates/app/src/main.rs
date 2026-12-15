//! Entry point of the host app, its CLI and the privileged input daemon.
#![deny(unsafe_op_in_unsafe_fn)]

use polter_app::cli;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--daemon") {
        polter_input::run_daemon();
    }
    if cli::should_handle(&args) {
        let code = cli::Cli::live().run(&args);
        std::process::exit(code);
    }
    if args.len() == 1 {
        cli::activate_existing_if_running();
    }
    polter_app::app::run(args);
}
