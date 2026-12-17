//! Choice of capture backend and recovery.
//!
//! Order: Desktop Duplication, Windows.Graphics.Capture, GDI. A lost duplication (mode change,
//! secure desktop, lock screen, full-screen exclusive game, device reset) is reopened on the
//! same backend for a grace period before the next backend takes over; a backend that cannot
//! work at all is skipped at once; while on a fallback the better backends are retried now and
//! then, so the session returns to them (after a UAC prompt, for example). A backend that
//! opens but never delivers a first image is treated as broken.

use super::BackendKind;
use crate::cursor::CursorShape;

/// Why a backend stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SourceError {
    /// The output was taken away for now (mode change, desktop switch, ...): reopen.
    AccessLost(String),
    /// The device was removed or reset: reopen with a new device.
    DeviceLost(String),
    /// The backend cannot work here.
    Failed(String),
}

impl SourceError {
    pub(crate) fn text(&self) -> &str {
        match self {
            SourceError::AccessLost(s) | SourceError::DeviceLost(s) | SourceError::Failed(s) => s,
        }
    }
}

/// Result of one grab.
pub(crate) struct Grab<T> {
    pub image: Option<(T, i64)>,
    pub shape: Option<CursorShape>,
}

impl<T> Grab<T> {
    pub(crate) fn nothing() -> Grab<T> {
        Grab {
            image: None,
            shape: None,
        }
    }
}

pub(crate) trait Source<T> {
    /// Waits up to `timeout_ms` for a new image (and pointer shape).
    fn grab(&mut self, timeout_ms: u32) -> Result<Grab<T>, SourceError>;
    /// A fresh copy of the last image, for a key frame on an idle screen.
    fn repeat(&mut self) -> Option<T>;
    /// Hint for polling backends.
    fn set_fps(&mut self, _fps: u32) {}
}

pub(crate) trait Opener<T> {
    fn open(&mut self, kind: BackendKind) -> Result<Box<dyn Source<T>>, SourceError>;
}

/// Reopen attempts of a lost backend go on this long before falling back.
pub(crate) const LOST_GRACE_NS: i64 = 2_000_000_000;
/// A newly opened backend must deliver its first image within this time.
pub(crate) const FIRST_IMAGE_NS: i64 = 2_000_000_000;
/// Pause between attempts when nothing could be opened.
pub(crate) const RETRY_NS: i64 = 250_000_000;
/// How often a better backend is retried while on a fallback.
pub(crate) const UPGRADE_NS: i64 = 3_000_000_000;

/// Something the capture loop reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Note {
    /// Now capturing with this backend.
    Using(BackendKind),
    /// The backend stopped (reason given); recovery follows.
    Lost(BackendKind, String),
    /// No backend could be opened; retrying.
    NoneAvailable(String),
    /// A backend could not be opened and was passed over.
    Skipped(BackendKind, String),
}

pub(crate) struct Selector<T, O: Opener<T>> {
    opener: O,
    order: Vec<BackendKind>,
    active: Option<(usize, Box<dyn Source<T>>)>,
    opened_at: i64,
    got_first: bool,
    lost: Option<(usize, i64)>,
    retry_at: i64,
    next_upgrade: i64,
    fps: u32,
    pub(crate) notes: Vec<Note>,
}

impl<T, O: Opener<T>> Selector<T, O> {
    pub(crate) fn new(opener: O, order: Vec<BackendKind>, fps: u32) -> Self {
        Selector {
            opener,
            order,
            active: None,
            opened_at: 0,
            got_first: false,
            lost: None,
            retry_at: 0,
            next_upgrade: 0,
            fps,
            notes: Vec::new(),
        }
    }

    pub(crate) fn active_kind(&self) -> Option<BackendKind> {
        self.active.as_ref().map(|(i, _)| self.order[*i])
    }

    pub(crate) fn set_fps(&mut self, fps: u32) {
        self.fps = fps;
        if let Some((_, s)) = &mut self.active {
            s.set_fps(fps);
        }
    }

    fn try_open(&mut self, index: usize, now: i64) -> Result<(), SourceError> {
        let kind = self.order[index];
        let mut source = self.opener.open(kind)?;
        source.set_fps(self.fps);
        self.active = Some((index, source));
        self.opened_at = now;
        self.got_first = false;
        self.notes.push(Note::Using(kind));
        Ok(())
    }

    /// Opens the first working backend in `range`; the last error otherwise.
    fn open_range(&mut self, range: std::ops::Range<usize>, now: i64) -> Result<(), String> {
        let mut last = String::from("no capture backend");
        for i in range.clone() {
            match self.try_open(i, now) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last = format!("{:?}: {}", self.order[i], e.text());
                    if range.len() > 1 || self.lost.is_none() {
                        self.notes
                            .push(Note::Skipped(self.order[i], e.text().to_string()));
                    }
                }
            }
        }
        Err(last)
    }

    fn ensure_open(&mut self, now: i64) {
        if self.active.is_some() || now < self.retry_at {
            return;
        }
        let result = match self.lost {
            Some((index, since)) if now - since < LOST_GRACE_NS => {
                self.open_range(index..index + 1, now)
            }
            Some((index, _)) => {
                let r = self.open_range(index + 1..self.order.len(), now);
                if r.is_err() {
                    // Everything after it failed too: start over from the best next time.
                    self.lost = None;
                }
                r
            }
            None => self.open_range(0..self.order.len(), now),
        };
        match result {
            Ok(()) => {
                if let Some((i, _)) = &self.active {
                    if self.lost.is_some_and(|(l, _)| l != *i) {
                        self.lost = None;
                    }
                }
                self.next_upgrade = now + UPGRADE_NS;
            }
            Err(e) => {
                self.retry_at = now + RETRY_NS;
                if self.lost.is_none() {
                    self.notes.push(Note::NoneAvailable(e));
                }
            }
        }
    }

    /// While on a fallback, tries the better backends again now and then.
    fn upgrade(&mut self, now: i64) {
        let Some((index, _)) = &self.active else {
            return;
        };
        let index = *index;
        if index == 0 || now < self.next_upgrade || !self.got_first {
            return;
        }
        self.next_upgrade = now + UPGRADE_NS;
        for better in 0..index {
            let kind = self.order[better];
            if let Ok(mut source) = self.opener.open(kind) {
                source.set_fps(self.fps);
                self.active = Some((better, source));
                self.opened_at = now;
                self.got_first = false;
                self.lost = None;
                self.notes.push(Note::Using(kind));
                return;
            }
        }
    }

    fn drop_active(&mut self, now: i64, error: SourceError) {
        let Some((index, _)) = self.active.take() else {
            return;
        };
        let kind = self.order[index];
        self.notes.push(Note::Lost(kind, error.text().to_string()));
        match error {
            SourceError::AccessLost(_) | SourceError::DeviceLost(_) => {
                let since = match self.lost {
                    Some((i, t)) if i == index => t,
                    _ => now,
                };
                self.lost = Some((index, since));
                self.retry_at = now; // reopen at once, the first attempt often works
            }
            SourceError::Failed(_) => {
                // Skip this backend: behave as if its grace had run out.
                self.lost = Some((index, now - LOST_GRACE_NS));
                self.retry_at = now;
            }
        }
    }

    /// One step: open or recover a backend if needed and grab.
    pub(crate) fn grab(&mut self, now: i64, timeout_ms: u32) -> Grab<T> {
        self.ensure_open(now);
        self.upgrade(now);
        let Some((_, source)) = &mut self.active else {
            return Grab::nothing();
        };
        match source.grab(timeout_ms) {
            Ok(g) => {
                if g.image.is_some() {
                    self.got_first = true;
                    if self
                        .lost
                        .is_some_and(|(i, _)| Some(i) == self.active.as_ref().map(|a| a.0))
                    {
                        self.lost = None;
                    }
                } else if !self.got_first && now - self.opened_at > FIRST_IMAGE_NS {
                    self.drop_active(now, SourceError::Failed("no first image".into()));
                }
                g
            }
            Err(e) => {
                self.drop_active(now, e);
                Grab::nothing()
            }
        }
    }

    pub(crate) fn repeat(&mut self) -> Option<T> {
        self.active.as_mut().and_then(|(_, s)| s.repeat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// A scripted backend: each grab pops the next step; when the script is empty it times out.
    #[derive(Clone, Debug)]
    enum Step {
        Image(u32),
        Nothing,
        Err(SourceError),
    }

    struct Fake {
        steps: VecDeque<Step>,
        last: Option<u32>,
    }

    impl Source<u32> for Fake {
        fn grab(&mut self, _: u32) -> Result<Grab<u32>, SourceError> {
            match self.steps.pop_front().unwrap_or(Step::Nothing) {
                Step::Image(v) => {
                    self.last = Some(v);
                    Ok(Grab {
                        image: Some((v, 0)),
                        shape: None,
                    })
                }
                Step::Nothing => Ok(Grab::nothing()),
                Step::Err(e) => Err(e),
            }
        }
        fn repeat(&mut self) -> Option<u32> {
            self.last
        }
    }

    type Plan = Vec<(BackendKind, VecDeque<Result<Vec<Step>, SourceError>>)>;

    /// Per backend: a queue of open results; each open pops one (an empty queue opens with an
    /// endless image stream tagged by kind).
    #[derive(Clone, Default)]
    struct Script(Rc<RefCell<Plan>>, Rc<RefCell<Vec<BackendKind>>>);

    impl Script {
        fn on(&self, kind: BackendKind, r: Result<Vec<Step>, SourceError>) {
            let mut s = self.0.borrow_mut();
            match s.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, q)) => q.push_back(r),
                None => s.push((kind, VecDeque::from([r]))),
            }
        }
    }

    impl Opener<u32> for Script {
        fn open(&mut self, kind: BackendKind) -> Result<Box<dyn Source<u32>>, SourceError> {
            self.1.borrow_mut().push(kind);
            let next = self
                .0
                .borrow_mut()
                .iter_mut()
                .find(|(k, _)| *k == kind)
                .and_then(|(_, q)| q.pop_front());
            let steps = match next {
                Some(r) => r?,
                None => vec![Step::Image(kind as u32 * 100)],
            };
            Ok(Box::new(Fake {
                steps: steps.into(),
                last: None,
            }))
        }
    }

    const ORDER: [BackendKind; 3] = [BackendKind::Dxgi, BackendKind::Wgc, BackendKind::Gdi];
    const MS: i64 = 1_000_000;

    fn selector(script: &Script) -> Selector<u32, Script> {
        Selector::new(script.clone(), ORDER.to_vec(), 30)
    }

    #[test]
    fn uses_the_best_backend_and_delivers_the_first_image() {
        let s = Script::default();
        let mut sel = selector(&s);
        let g = sel.grab(0, 10);
        assert_eq!(g.image.map(|i| i.0), Some(0));
        assert_eq!(sel.active_kind(), Some(BackendKind::Dxgi));
        assert_eq!(sel.notes, vec![Note::Using(BackendKind::Dxgi)]);
    }

    #[test]
    fn access_lost_reopens_the_same_backend() {
        let s = Script::default();
        s.on(
            BackendKind::Dxgi,
            Ok(vec![
                Step::Image(1),
                Step::Err(SourceError::AccessLost("mode change".into())),
            ]),
        );
        // Reopen fails twice (mode change in progress), then works.
        s.on(
            BackendKind::Dxgi,
            Err(SourceError::AccessLost("busy".into())),
        );
        s.on(
            BackendKind::Dxgi,
            Err(SourceError::AccessLost("busy".into())),
        );
        s.on(BackendKind::Dxgi, Ok(vec![Step::Image(2)]));
        let mut sel = selector(&s);
        assert!(sel.grab(0, 10).image.is_some());
        assert!(sel.grab(10 * MS, 10).image.is_none()); // lost
        for t in 1..20 {
            let g = sel.grab(10 * MS + t * 100 * MS, 10);
            if let Some((v, _)) = g.image {
                assert_eq!(v, 2);
                break;
            }
        }
        assert_eq!(sel.active_kind(), Some(BackendKind::Dxgi));
        assert!(
            !s.1.borrow().contains(&BackendKind::Wgc),
            "never fell back: {:?}",
            s.1.borrow()
        );
    }

    #[test]
    fn persistent_loss_falls_back_then_upgrades() {
        let s = Script::default();
        s.on(
            BackendKind::Dxgi,
            Ok(vec![
                Step::Image(1),
                Step::Err(SourceError::AccessLost("secure desktop".into())),
            ]),
        );
        for _ in 0..40 {
            s.on(
                BackendKind::Dxgi,
                Err(SourceError::AccessLost("E_ACCESSDENIED".into())),
            );
        }
        let mut sel = selector(&s);
        sel.grab(0, 10);
        let mut t = 0;
        while sel.active_kind() != Some(BackendKind::Wgc) {
            t += 100 * MS;
            sel.grab(t, 10);
            assert!(t < 5_000 * MS, "no fallback");
        }
        assert!(t >= LOST_GRACE_NS, "fell back before the grace ran out");
        // Later the secure desktop is gone: DXGI opens again and wins.
        s.0.borrow_mut()
            .iter_mut()
            .find(|(k, _)| *k == BackendKind::Dxgi)
            .unwrap()
            .1
            .clear();
        while sel.active_kind() != Some(BackendKind::Dxgi) {
            t += 100 * MS;
            sel.grab(t, 10);
            assert!(t < 20_000 * MS, "no upgrade");
        }
    }

    #[test]
    fn broken_backends_are_skipped_at_once() {
        let s = Script::default();
        s.on(
            BackendKind::Dxgi,
            Err(SourceError::Failed("no D3D11 adapter".into())),
        );
        s.on(
            BackendKind::Wgc,
            Err(SourceError::Failed("not supported".into())),
        );
        let mut sel = selector(&s);
        let g = sel.grab(0, 10);
        assert_eq!(g.image.map(|i| i.0), Some(200));
        assert_eq!(sel.active_kind(), Some(BackendKind::Gdi));
    }

    #[test]
    fn no_first_image_means_broken() {
        let s = Script::default();
        s.on(BackendKind::Dxgi, Ok(vec![]));
        let mut sel = selector(&s);
        let mut t = 0;
        while sel.active_kind() != Some(BackendKind::Wgc) {
            sel.grab(t, 10);
            t += 100 * MS;
            assert!(t < 5_000 * MS);
        }
        assert!(t > FIRST_IMAGE_NS);
    }

    #[test]
    fn device_lost_mid_stream_recovers_and_repeat_works() {
        let s = Script::default();
        s.on(
            BackendKind::Dxgi,
            Ok(vec![
                Step::Image(1),
                Step::Err(SourceError::DeviceLost("removed".into())),
            ]),
        );
        s.on(BackendKind::Dxgi, Ok(vec![Step::Image(5)]));
        let mut sel = selector(&s);
        sel.grab(0, 10);
        assert_eq!(sel.repeat(), Some(1));
        sel.grab(MS, 10);
        assert_eq!(sel.repeat(), None);
        assert_eq!(sel.grab(2 * MS, 10).image.map(|i| i.0), Some(5));
    }

    #[test]
    fn nothing_works_retries_with_pauses() {
        let s = Script::default();
        for k in ORDER {
            for _ in 0..100 {
                s.on(k, Err(SourceError::Failed("x".into())));
            }
        }
        let mut sel = selector(&s);
        for t in 0..10 {
            sel.grab(t * 10 * MS, 10);
        }
        // 100 ms of trying at a 250 ms retry pause: one round of three opens, maybe two.
        assert!(s.1.borrow().len() <= 6, "{}", s.1.borrow().len());
        assert!(sel
            .notes
            .iter()
            .any(|n| matches!(n, Note::NoneAvailable(_))));
    }
}
