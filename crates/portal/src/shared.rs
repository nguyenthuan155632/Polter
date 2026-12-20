//! One portal session for the whole process, shared by screen capture, input and the clipboard.
//!
//! The desktop asks the user before a session starts, so the host must not open one per user of
//! it: [`SharedSession::get`] opens the session once and hands the same one to every caller,
//! waiting callers included. A session the desktop or the user ended is opened again by the next
//! `get`. The restore token of every successful open is passed to the [`TokenStore`], since
//! tokens are single use.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::dbus::lock;
use crate::{Error, Event, Options, Progress, Session};

type SaveToken = Box<dyn Fn(Option<&str>) + Send + Sync>;

/// Where the restore token lives between runs.
pub struct TokenStore {
    /// The saved token, if any.
    pub load: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// Saves a new token (`None` forgets it).
    pub save: SaveToken,
}

/// What the shared session is doing, for status reports and the viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// No session, and none is being opened.
    Idle,
    /// Asking the portal for a session; no question is shown yet.
    Opening,
    /// The desktop shows its question to the user at the computer.
    WaitingForApproval {
        /// Seconds since the question was asked.
        seconds: u32,
    },
    /// A session is open.
    Ready,
    /// The last open failed.
    Failed(Error),
    /// The desktop or the user ended the session; the next use opens a new one.
    Closed,
}

type StatusListener = Arc<dyn Fn(&Status) + Send + Sync>;
type EventListener = Arc<dyn Fn(&Event) + Send + Sync>;

struct State {
    session: Option<Arc<Session>>,
    opening: bool,
    /// Counts finished opens, so a waiting caller can tell its open finished.
    opens: u64,
    /// Error of the last finished open, if it failed.
    open_error: Option<Error>,
    /// Why [`SharedSession::get`] does not open a session: the last open failed or the session
    /// was ended at the computer. Only [`SharedSession::get_retrying`] asks again, so input
    /// events never raise a new question at the computer one after another.
    blocked: Option<Error>,
    status: Status,
}

/// The process-wide session; see the module documentation.
pub struct SharedSession {
    state: Mutex<State>,
    changed: Condvar,
    tokens: Mutex<Option<Arc<TokenStore>>>,
    status_listener: Mutex<Option<StatusListener>>,
    event_listeners: Mutex<Vec<(u64, EventListener)>>,
    next_listener: AtomicU64,
    /// Set by [`SharedSession::cancel_open`]; the open in progress gives up.
    cancel: AtomicBool,
    options: Mutex<Options>,
}

/// The process-wide shared session.
pub fn shared() -> &'static SharedSession {
    static SHARED: OnceLock<SharedSession> = OnceLock::new();
    SHARED.get_or_init(SharedSession::new)
}

impl SharedSession {
    fn new() -> SharedSession {
        SharedSession {
            state: Mutex::new(State {
                session: None,
                opening: false,
                opens: 0,
                open_error: None,
                blocked: None,
                status: Status::Idle,
            }),
            changed: Condvar::new(),
            tokens: Mutex::new(None),
            status_listener: Mutex::new(None),
            event_listeners: Mutex::new(Vec::new()),
            next_listener: AtomicU64::new(1),
            cancel: AtomicBool::new(false),
            options: Mutex::new(Options::default()),
        }
    }

    /// Sets where restore tokens are loaded from and saved to.
    pub fn set_token_store(&self, store: TokenStore) {
        *lock(&self.tokens) = Some(Arc::new(store));
    }

    /// Sets the options of later opens (the restore token is taken from the token store).
    pub fn set_options(&self, options: Options) {
        *lock(&self.options) = options;
    }

    /// Sets the one listener told about every status change (on the thread that changed it).
    pub fn set_status_listener(&self, listener: Option<StatusListener>) {
        *lock(&self.status_listener) = listener;
    }

    /// Adds a listener for session events (clipboard changes, closing); returns its id.
    pub fn add_event_listener(&self, listener: impl Fn(&Event) + Send + Sync + 'static) -> u64 {
        let id = self.next_listener.fetch_add(1, Ordering::SeqCst);
        lock(&self.event_listeners).push((id, Arc::new(listener)));
        id
    }

    /// Removes an event listener.
    pub fn remove_event_listener(&self, id: u64) {
        lock(&self.event_listeners).retain(|(i, _)| *i != id);
    }

    /// The current status.
    pub fn status(&self) -> Status {
        lock(&self.state).status.clone()
    }

    /// The open session, without opening one.
    pub fn current(&self) -> Option<Arc<Session>> {
        lock(&self.state).session.clone().filter(|s| !s.is_closed())
    }

    /// The open session, opening it first when there is none (which may wait for the user at
    /// the computer, up to the approval timeout). Callers that arrive while it opens wait for
    /// the same open and get its result. After a failed open, or once the session was ended at
    /// the computer, this returns that error until [`SharedSession::get_retrying`] is called.
    pub fn get(&self) -> Result<Arc<Session>, Error> {
        self.get_inner(false)
    }

    /// Like [`SharedSession::get`], but asks again after a failure or a session ended at the
    /// computer: for a new connection or an explicit retry by the viewer.
    pub fn get_retrying(&self) -> Result<Arc<Session>, Error> {
        self.get_inner(true)
    }

    fn get_inner(&self, retry: bool) -> Result<Arc<Session>, Error> {
        let mut state = lock(&self.state);
        if state.opening {
            // Another caller is opening: its result answers this caller too, rather than
            // asking the user a second time.
            let opens = state.opens;
            while state.opening && state.opens == opens {
                state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if let Some(session) = state.session.as_ref().filter(|s| !s.is_closed()) {
                return Ok(Arc::clone(session));
            }
            if let Some(e) = state.open_error.clone() {
                return Err(e);
            }
        }
        if let Some(session) = state.session.as_ref().filter(|s| !s.is_closed()) {
            return Ok(Arc::clone(session));
        }
        if retry {
            state.blocked = None;
        } else if let Some(e) = state.blocked.clone() {
            return Err(e);
        }
        state.opening = true;
        state.session = None;
        drop(state);
        self.cancel.store(false, Ordering::SeqCst);
        self.publish(Status::Opening);

        let result = self.open();
        let mut state = lock(&self.state);
        state.opening = false;
        state.opens += 1;
        state.open_error = result.as_ref().err().cloned();
        state.blocked = state.open_error.clone();
        let status = match &result {
            Ok(session) => {
                state.session = Some(Arc::clone(session));
                Status::Ready
            }
            Err(e) => Status::Failed(e.clone()),
        };
        drop(state);
        self.publish(status);
        self.changed.notify_all();
        result
    }

    fn open(&self) -> Result<Arc<Session>, Error> {
        let tokens = lock(&self.tokens).clone();
        let mut options = lock(&self.options).clone();
        options.restore_token = tokens.as_ref().and_then(|t| (t.load)());
        let session = Session::open(
            &options,
            |event| shared().dispatch(event),
            |progress| {
                let Progress::WaitingForApproval { seconds } = progress;
                self.publish(Status::WaitingForApproval { seconds });
                !self.cancel.load(Ordering::SeqCst)
            },
        )?;
        if let (Some(tokens), Some(token)) = (tokens, session.restore_token()) {
            (tokens.save)(Some(token));
        }
        Ok(Arc::new(session))
    }

    fn dispatch(&self, event: Event) {
        if event == Event::Closed {
            // Only the current session ending is news: one this process closed itself (an idle
            // session, or one replaced) was taken out of the state before.
            let current = {
                let mut state = lock(&self.state);
                let ended = state.session.as_ref().is_some_and(|s| s.is_closed());
                if ended {
                    state.session = None;
                    state.blocked = Some(Error::SessionClosed);
                }
                ended
            };
            if current {
                self.publish(Status::Closed);
            }
        }
        let listeners: Vec<EventListener> = lock(&self.event_listeners)
            .iter()
            .map(|(_, l)| Arc::clone(l))
            .collect();
        for listener in listeners {
            listener(&event);
        }
    }

    fn publish(&self, status: Status) {
        lock(&self.state).status = status.clone();
        let listener = lock(&self.status_listener).clone();
        if let Some(listener) = listener {
            listener(&status);
        }
    }

    /// Makes an open that waits for the user give up (with [`Error::NotApproved`]).
    pub fn cancel_open(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Closes the session, if one is open. Users still holding it keep it until they drop it.
    pub fn close(&self) {
        let taken = {
            let mut state = lock(&self.state);
            if state.session.is_some() && !state.opening {
                state.status = Status::Idle;
            }
            state.session.take()
        };
        drop(taken);
    }
}

/// A window picked at the computer: its own portal session ([`Session::open_window`]) and
/// the one stream showing it.
pub struct WindowPick {
    /// The number the host shares it under.
    pub id: u32,
    session: Arc<Session>,
    stream: u32,
    /// Picture size in pixels, as the capture last saw it.
    size: Mutex<(u32, u32)>,
    /// Picture pixels per point of the window (the scale of its monitor).
    scale: Mutex<f64>,
    ended: AtomicBool,
}

impl WindowPick {
    /// The window's session.
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// The window's stream in that session.
    pub fn stream(&self) -> u32 {
        self.stream
    }

    /// Picture size in pixels.
    pub fn size(&self) -> (u32, u32) {
        *lock(&self.size)
    }

    /// A picture of the window had this size (the stream's format size is not the window's).
    pub fn set_size(&self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            *lock(&self.size) = (width, height);
        }
    }

    /// The window's pictures have `pixels_per_point` pixels per point (the scale of the
    /// monitor it is on, which the portal does not give; the capture works it out).
    pub fn set_scale(&self, pixels_per_point: f64) {
        if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
            *lock(&self.scale) = pixels_per_point;
        }
    }

    /// The pointer can be moved on the window (else it may only be watched).
    pub fn controllable(&self) -> bool {
        self.session.input_allowed()
    }

    /// The window is still shown: not closed, its stream not ended.
    pub fn alive(&self) -> bool {
        !self.ended.load(Ordering::SeqCst) && !self.session.is_closed()
    }

    /// The window's stream ended (the window closed).
    pub fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
    }

    /// Moves the pointer to `(x, y)` in the window's picture pixels; mutter maps the stream's
    /// coordinates into the window wherever it is.
    pub fn pointer_move(&self, x: f64, y: f64) -> Result<(), Error> {
        if !self.alive() {
            return Err(Error::SessionClosed);
        }
        let (x, y) = stream_point(self.size(), *lock(&self.scale), x, y);
        self.session.pointer_move(self.stream, x, y)
    }
}

/// The point of a window stream for `(x, y)` in its picture pixels, the picture being `size`
/// pixels at `scale` pixels per point: mutter takes motion on a window stream in the window's
/// points (from the picture's top left corner), while the picture is in the monitor's pixels.
fn stream_point(size: (u32, u32), scale: f64, x: f64, y: f64) -> (f64, f64) {
    let x = x.clamp(0.0, f64::from(size.0.max(1) - 1));
    let y = y.clamp(0.0, f64::from(size.1.max(1) - 1));
    (x / scale, y / scale)
}

/// Size of the first picture of a window stream. Mutter's window streams negotiate a buffer of
/// the monitor's size and send pictures cropped to the window, so the format's size says
/// nothing about the window.
fn first_picture_size(session: &Session, stream: u32) -> Option<(u32, u32)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let capture = session
        .capture(stream, move |event| {
            if let crate::CaptureEvent::Frame(f) = event {
                let _ = lock(&tx).send((f.width, f.height));
            }
        })
        .ok()?;
    let size = rx.recv_timeout(std::time::Duration::from_secs(3)).ok();
    drop(capture);
    size
}

/// Numbers of picked windows carry this tag, so they never meet another window system's.
const PICK_TAG: u32 = 0x7E00_0000;

/// The windows picked at the computer; see [`window_picker`].
pub struct WindowPicker {
    picks: Mutex<Vec<Arc<WindowPick>>>,
    next: AtomicU64,
    /// Held while the desktop's dialog is up: one question at a time.
    asking: Mutex<()>,
    offered: OnceLock<bool>,
}

/// The process-wide picker of single windows (GNOME and KDE Plasma, whose portals let the user
/// at the computer choose one window, but give an app no window list).
pub fn window_picker() -> &'static WindowPicker {
    static PICKER: OnceLock<WindowPicker> = OnceLock::new();
    PICKER.get_or_init(|| WindowPicker {
        picks: Mutex::new(Vec::new()),
        next: AtomicU64::new(1),
        asking: Mutex::new(()),
        offered: OnceLock::new(),
    })
}

/// Whether a window session can take the pointer here: GNOME's portal starts window streams in
/// RemoteDesktop sessions and mutter maps pointer motion on them into the window; KDE's starts
/// window streams only in plain ScreenCast sessions, so a picked window is view only there.
pub fn window_control_offered(current_desktop: &str) -> bool {
    current_desktop
        .split(':')
        .any(|d| d.eq_ignore_ascii_case("gnome"))
}

impl WindowPicker {
    /// Whether the portal can share single windows (asked once).
    pub fn offered(&self) -> bool {
        *self
            .offered
            .get_or_init(crate::session::window_sources_offered)
    }

    /// Shows the desktop's dialog and waits until the user at the computer picked a window
    /// or refused; `waiting` hears the seconds the question has been up (return `false` to
    /// give up). Fails with [`Error::Portal`] while another pick is asking.
    pub fn pick(&self, mut waiting: impl FnMut(u32) -> bool) -> Result<Arc<WindowPick>, Error> {
        let Ok(_asking) = self.asking.try_lock() else {
            return Err(Error::Portal(
                "the computer is already showing a window choice".into(),
            ));
        };
        let id = PICK_TAG | (self.next.fetch_add(1, Ordering::SeqCst) as u32 & 0x00FF_FFFF);
        let control =
            window_control_offered(&std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default());
        let options = Options {
            clipboard: false,
            ..lock(&shared().options).clone()
        };
        let session = Session::open_window(
            &options,
            control,
            move |event| {
                if event == Event::Closed {
                    window_picker().ended(id);
                }
            },
            |Progress::WaitingForApproval { seconds }| waiting(seconds),
        )?;
        let stream = session.streams()[0].clone();
        let size = first_picture_size(&session, stream.id)
            .unwrap_or((stream.pixel_width, stream.pixel_height));
        let pick = Arc::new(WindowPick {
            id,
            session: Arc::new(session),
            stream: stream.id,
            size: Mutex::new(size),
            scale: Mutex::new(1.0),
            ended: AtomicBool::new(false),
        });
        let mut picks = lock(&self.picks);
        picks.retain(|p| p.alive());
        picks.push(Arc::clone(&pick));
        Ok(pick)
    }

    /// The picked window `id`, while it is shown.
    pub fn get(&self, id: u32) -> Option<Arc<WindowPick>> {
        lock(&self.picks)
            .iter()
            .find(|p| p.id == id && p.alive())
            .cloned()
    }

    /// Whether `id` is the number of a picked window (shown or not).
    pub fn is_pick(id: u32) -> bool {
        id & 0xFF00_0000 == PICK_TAG
    }

    /// Window `id` closed (its session or stream ended).
    pub fn ended(&self, id: u32) {
        if let Some(pick) = lock(&self.picks).iter().find(|p| p.id == id) {
            pick.end();
        }
    }

    /// Nobody shares window `id` any more: its session closes once the last user drops it.
    pub fn release(&self, id: u32) {
        lock(&self.picks).retain(|p| p.id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_pointer_points_are_in_the_window_s_points() {
        assert_eq!(stream_point((800, 600), 1.0, 228.0, 302.0), (228.0, 302.0));
        // Scale 2: picture pixels are halved (seen on GNOME 50: picture pixel (228, 302) of a
        // window on a scale 2 monitor lands at point (114, 151) of the window).
        assert_eq!(stream_point((1256, 858), 2.0, 228.0, 302.0), (114.0, 151.0));
        assert_eq!(stream_point((1256, 858), 1.5, 300.0, 150.0), (200.0, 100.0));
        // Outside the picture: kept to its edge.
        assert_eq!(stream_point((1256, 858), 2.0, 5000.0, -3.0), (627.5, 0.0));
    }

    #[test]
    fn only_gnome_lets_a_picked_window_take_the_pointer() {
        assert!(window_control_offered("GNOME"));
        assert!(window_control_offered("ubuntu:GNOME"));
        assert!(!window_control_offered("KDE"));
        assert!(!window_control_offered(""));
    }

    #[test]
    fn picked_window_numbers_are_tagged() {
        assert!(WindowPicker::is_pick(PICK_TAG | 5));
        assert!(!WindowPicker::is_pick(0x0040_0007));
    }
}
