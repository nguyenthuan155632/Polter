//! Waits for a stop request (Ctrl+C, Ctrl+Break, close, logoff) and prints its reason; used by
//! the stop test and for checking a real console by hand.

#[cfg(target_os = "windows")]
fn main() {
    use polter_win_system::run;
    use std::io::Write;
    run::install_stop_handlers().expect("handlers");
    println!("ready");
    let _ = std::io::stdout().flush();
    let reason = run::wait_for_stop(std::time::Duration::from_secs(20));
    println!("stop: {reason:?}");
    let _ = std::io::stdout().flush();
    run::stop_finished();
}

#[cfg(not(target_os = "windows"))]
fn main() {}
