//! The privacy screen: while a live session asks for it, the physical displays are black, so
//! nobody at the computer sees what the viewer does; the stream itself is unchanged.
//!
//! The displays are dark while at least one live session wants it and the screen is neither
//! locked nor showing the screen saver (a person at the computer must see the lock screen to
//! log in). While some session wants it, a ticker looks again every [`TICK`]: it lights the
//! displays up under the lock screen, darkens them again once it is gone, darkens displays
//! attached meanwhile and puts back what Night Shift, True Tone or a wake reset. The displays
//! light up as soon as the last such session turns it off or ends, and when the host quits.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

/// How often the screen is looked at again while some session wants it dark.
pub const TICK: Duration = Duration::from_secs(1);

/// The displays' side of the privacy screen; replaced by a double in tests.
pub trait Blackout: Send + Sync {
    /// Turns every physical display black (again).
    fn black_out(&self);
    /// Puts every display's colours back.
    fn light_up(&self);
    /// Whether the screen is locked or showing the screen saver.
    fn covered(&self) -> bool;
}

/// The displays of this computer.
struct LiveBlackout;

impl Blackout for LiveBlackout {
    fn black_out(&self) {
        polter_platform::black_out();
    }

    fn light_up(&self) {
        polter_platform::light_up();
    }

    fn covered(&self) -> bool {
        polter_platform::screen_covered()
    }
}

/// The live displays; `None` where they cannot be blacked out (on Linux that depends on the
/// desktop).
pub fn live() -> Option<Arc<dyn Blackout>> {
    polter_platform::blackout_offered().then(|| Arc::new(LiveBlackout) as Arc<dyn Blackout>)
}

/// Whether the displays should be dark: some live session wants it and nothing covers the
/// screen.
pub fn should_be_dark(wanted: bool, covered: bool) -> bool {
    wanted && !covered
}

/// Whether a session is still live.
pub type SessionProbe = Box<dyn Fn(&str) -> bool + Send + Sync>;

#[derive(Default)]
struct PrivacyState {
    /// Sessions that asked for the privacy screen.
    wanted: HashSet<String>,
    /// Whether the displays were last made dark.
    dark: bool,
    /// Whether the ticker runs.
    ticking: bool,
}

/// Which sessions want the privacy screen, and the displays following them.
pub struct PrivacyScreen {
    me: Weak<PrivacyScreen>,
    blackout: Arc<dyn Blackout>,
    alive: SessionProbe,
    tick: Duration,
    state: Mutex<PrivacyState>,
}

impl PrivacyScreen {
    /// Follows the sessions `alive` reports live, looking again every `tick` while some want
    /// the displays dark.
    pub fn new(blackout: Arc<dyn Blackout>, alive: SessionProbe, tick: Duration) -> Arc<Self> {
        Arc::new_cyclic(|me| PrivacyScreen {
            me: me.clone(),
            blackout,
            alive,
            tick,
            state: Mutex::new(PrivacyState::default()),
        })
    }

    /// Turns the privacy screen on or off for `session`.
    pub fn set(&self, session: &str, on: bool) {
        let start = {
            let mut state = self.lock();
            if on {
                state.wanted.insert(session.to_string());
            } else {
                state.wanted.remove(session);
            }
            self.settle(&mut state);
            let start = !state.wanted.is_empty() && !state.ticking;
            state.ticking |= start;
            start
        };
        if start {
            self.start_ticker();
        }
    }

    /// Forgets the sessions that ended, lighting the displays up when none wants them dark.
    pub fn forget_ended(&self) {
        let mut state = self.lock();
        self.settle(&mut state);
    }

    /// Looks at the screen again; `false` once no session wants it dark (the ticker stops).
    pub fn tick(&self) -> bool {
        let mut state = self.lock();
        self.settle(&mut state);
        if state.wanted.is_empty() {
            state.ticking = false;
        }
        state.ticking
    }

    /// Forgets every session and lights the displays up (the host is quitting).
    pub fn release(&self) {
        let mut state = self.lock();
        state.wanted.clear();
        self.settle(&mut state);
    }

    /// Whether the displays are dark.
    pub fn is_dark(&self) -> bool {
        self.lock().dark
    }

    fn lock(&self) -> MutexGuard<'_, PrivacyState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drops ended sessions, then darkens the displays (again) or lights them up.
    fn settle(&self, state: &mut PrivacyState) {
        state.wanted.retain(|session| (self.alive)(session));
        let wanted = !state.wanted.is_empty();
        if should_be_dark(wanted, wanted && self.blackout.covered()) {
            self.blackout.black_out();
            state.dark = true;
        } else if state.dark {
            self.blackout.light_up();
            state.dark = false;
        }
    }

    fn start_ticker(&self) {
        let me = self.me.clone();
        let tick = self.tick;
        let started = std::thread::Builder::new()
            .name("privacy-screen".into())
            .spawn(move || loop {
                std::thread::sleep(tick);
                match me.upgrade() {
                    Some(screen) if screen.tick() => {}
                    _ => return,
                }
            });
        if started.is_err() {
            self.lock().ticking = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    /// Displays that log what was done to them.
    #[derive(Default)]
    struct Panel {
        calls: Mutex<Vec<&'static str>>,
        covered: AtomicBool,
    }

    impl Panel {
        fn calls(&self) -> Vec<&'static str> {
            std::mem::take(&mut *self.calls.lock().unwrap())
        }
    }

    impl Blackout for Panel {
        fn black_out(&self) {
            self.calls.lock().unwrap().push("dark");
        }
        fn light_up(&self) {
            self.calls.lock().unwrap().push("light");
        }
        fn covered(&self) -> bool {
            self.covered.load(Ordering::SeqCst)
        }
    }

    /// A privacy screen on `panel` whose live sessions are `live`, ticked by hand.
    fn screen(panel: &Arc<Panel>, live: &Arc<Mutex<Vec<&'static str>>>) -> Arc<PrivacyScreen> {
        let live = live.clone();
        PrivacyScreen::new(
            panel.clone(),
            Box::new(move |id| live.lock().unwrap().contains(&id)),
            Duration::from_secs(3600),
        )
    }

    #[test]
    fn dark_only_when_wanted_and_nothing_covers_the_screen() {
        assert!(should_be_dark(true, false));
        assert!(!should_be_dark(true, true));
        assert!(!should_be_dark(false, false));
        assert!(!should_be_dark(false, true));
    }

    #[test]
    fn the_displays_stay_dark_until_the_last_session_turns_it_off() {
        let panel = Arc::new(Panel::default());
        let live = Arc::new(Mutex::new(vec!["A", "B"]));
        let privacy = screen(&panel, &live);
        privacy.set("A", true);
        privacy.set("B", true);
        assert!(privacy.is_dark());
        assert_eq!(panel.calls(), ["dark", "dark"]);
        privacy.set("A", false);
        assert!(privacy.is_dark());
        privacy.set("B", false);
        assert!(!privacy.is_dark());
        assert_eq!(panel.calls(), ["dark", "light"]);
        // Nothing to undo once lit.
        privacy.set("B", false);
        assert!(panel.calls().is_empty());
    }

    #[test]
    fn an_ended_session_lights_the_displays_up() {
        let panel = Arc::new(Panel::default());
        let live = Arc::new(Mutex::new(vec!["A"]));
        let privacy = screen(&panel, &live);
        privacy.set("A", true);
        live.lock().unwrap().clear();
        privacy.forget_ended();
        assert!(!privacy.is_dark());
        assert_eq!(panel.calls(), ["dark", "light"]);
        // A session that is gone already cannot darken them.
        privacy.set("A", true);
        assert!(!privacy.is_dark());
        assert!(panel.calls().is_empty());
    }

    #[test]
    fn the_lock_screen_shows_and_the_ticker_darkens_again_once_it_is_gone() {
        let panel = Arc::new(Panel::default());
        let live = Arc::new(Mutex::new(vec!["A"]));
        let privacy = screen(&panel, &live);
        panel.covered.store(true, Ordering::SeqCst);
        privacy.set("A", true);
        assert!(!privacy.is_dark());
        assert!(panel.calls().is_empty());
        panel.covered.store(false, Ordering::SeqCst);
        assert!(privacy.tick());
        assert!(privacy.is_dark());
        // Each look while dark puts the black back, for reset tables and new displays.
        assert!(privacy.tick());
        assert_eq!(panel.calls(), ["dark", "dark"]);
        panel.covered.store(true, Ordering::SeqCst);
        assert!(privacy.tick());
        assert!(!privacy.is_dark());
        assert_eq!(panel.calls(), ["light"]);
    }

    #[test]
    fn quitting_lights_the_displays_up_and_stops_the_ticker() {
        let panel = Arc::new(Panel::default());
        let live = Arc::new(Mutex::new(vec!["A"]));
        let privacy = screen(&panel, &live);
        privacy.set("A", true);
        privacy.release();
        assert!(!privacy.is_dark());
        assert_eq!(panel.calls(), ["dark", "light"]);
        assert!(!privacy.tick());
    }

    #[test]
    fn the_ticker_runs_only_while_a_session_wants_it() {
        let panel = Arc::new(Panel::default());
        let live: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(vec!["A"]));
        let probe = live.clone();
        let privacy = PrivacyScreen::new(
            panel.clone(),
            Box::new(move |id| probe.lock().unwrap().contains(&id)),
            Duration::from_millis(5),
        );
        privacy.set("A", true);
        let wait_for = |done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            done()
        };
        assert!(wait_for(&|| panel.calls.lock().unwrap().len() >= 3));
        live.lock().unwrap().clear();
        assert!(wait_for(&|| !privacy.lock().ticking));
        assert!(!privacy.is_dark());
        assert_eq!(panel.calls().last(), Some(&"light"));
    }
}
