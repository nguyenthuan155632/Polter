//! The shared-window API at the crate root on Linux. Nothing is injected: no key or button is
//! ever held, so aiming the session elsewhere has nothing to release.
#![cfg(target_os = "linux")]

use polter_input::{PlatformInputSession, WindowFrame, WindowTarget};

struct Fixed(WindowFrame);

impl WindowTarget for Fixed {
    fn frame(&mut self, _fresh: bool) -> Option<WindowFrame> {
        Some(self.0)
    }

    fn bring_forward(&mut self) -> bool {
        true
    }
}

#[test]
fn a_session_can_be_aimed_at_a_window_and_back() {
    let frame = WindowFrame {
        x: 10.0,
        y: 20.0,
        width: 300.0,
        height: 200.0,
    };
    let mut session = PlatformInputSession::new(0);
    session.set_window(Some(Box::new(Fixed(frame))));
    session.follow_window(Box::new(Fixed(frame)));
    session.set_window(None);
    assert!(session.problem().is_none());
}
