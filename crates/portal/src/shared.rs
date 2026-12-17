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
