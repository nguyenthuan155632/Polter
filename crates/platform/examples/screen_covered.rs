//! Asks whether the screen is covered every 20 ms for a while and prints each change, then the
//! last answer, for checking lockers by hand. Usage: `screen_covered [SECONDS]` (default 1).

use std::time::{Duration, Instant};

fn main() {
    let seconds: f64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.0);
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    let mut last = None;
    while Instant::now() < end {
        let covered = polter_platform::screen_covered();
        if last != Some(covered) {
            println!("covered {covered}");
            last = Some(covered);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("covered {}", polter_platform::screen_covered());
}
