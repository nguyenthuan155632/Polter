//! The host state machine and every `/api/` handler behind the HTTP server.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use polter_http::Response;
use polter_json::{Object, Value};
use polter_media::{
    AnswerRequest, CaptureLimits, CaptureSource, ColourFormat, ContentPriority, EngineConfig,
    EngineHooks, InputSession, MediaError, MediaTransportBackend, StreamHub, ViewerNode,
};
use polter_net::wol::{self, LanSegment, WakeContext, WakeOutcome};
use polter_net::{desktops, direct, tailnet, LanAccess, TailnetAccess};
use polter_transfer::{DropResult, DropTargetResult, PastedFile, PlatformTransfer};

use crate::main_thread::{display_row_json, on_main, MainExecutor};
use crate::privacy::{Blackout, PrivacyScreen};
use crate::server::{json_response, ApiCall};
use crate::thumbnail::{StillCamera, StillError, Thumbnails};
use crate::window::{
    read_fit, read_room, read_window_id, RoomDisplays, WindowReport, WindowShares, WindowSystem,
};

#[path = "host_tabs.rs"]
mod host_tabs;

/// Frame rates a viewer may ask for.
pub const FRAME_RATE_CHOICES: [i64; 4] = [30, 60, 90, 120];
/// Grace period before physical display modes are restored after the last session.
pub const DISPLAY_RESTORE_DELAY: Duration = Duration::from_secs(3);
/// Text recorded as the last session error when the viewer is controlling this host; also
/// how the engine hook reports that case.
pub const REVERSE_CONTROL_TEXT: &str =
    "The operation couldn’t be completed. (ReverseControlActive error 1.)";

/// An API failure: message, HTTP status and optional machine-readable code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    /// User-facing message.
    pub message: String,
    /// HTTP status.
    pub status: u16,
    /// `code` field of the error body.
    pub code: Option<&'static str>,
}

impl HostError {
    /// Error with a status.
    pub fn new(message: impl Into<String>, status: u16) -> HostError {
        HostError {
            message: message.into(),
            status,
            code: None,
        }
    }

    /// JSON error response.
    pub fn response(&self) -> Response {
        Response::error_with(&self.message, self.status, self.code, false)
    }
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<polter_net::Error> for HostError {
    fn from(e: polter_net::Error) -> Self {
        HostError::new(e.message(), e.status().unwrap_or(500))
    }
}

impl From<polter_net::PlatformError> for HostError {
    fn from(e: polter_net::PlatformError) -> Self {
        HostError::new(e.message, e.status)
    }
}

impl From<polter_platform::SystemError> for HostError {
    fn from(e: polter_platform::SystemError) -> Self {
        HostError::new(e.message(), e.status())
    }
}

impl From<polter_transfer::TransferError> for HostError {
    fn from(e: polter_transfer::TransferError) -> Self {
        HostError::new(e.message, e.status)
    }
}

impl From<polter_json::FieldError> for HostError {
    fn from(e: polter_json::FieldError) -> Self {
        HostError::new(e.message(), 400)
    }
}

impl From<MediaError> for HostError {
    fn from(e: MediaError) -> Self {
        let text = e.to_string();
        if text == REVERSE_CONTROL_TEXT {
            return HostError {
                message: "This host is already being controlled from another device.".to_string(),
                status: 409,
                code: Some("reverse-control"),
            };
        }
        HostError::new(text, 500)
    }
}

type HostResult<T> = Result<T, HostError>;

/// Runs a native file drop with a fallback (files, x, y, display, fallback).
pub type DropFn =
    Arc<dyn Fn(&[PathBuf], f64, f64, u32, &mut dyn FnMut() -> bool) -> DropResult + Send + Sync>;

/// The system services the host reads; replaced by doubles in tests.
#[derive(Clone)]
pub struct HostSystem {
    /// Settings file (direct network, Wake-on-LAN cache).
    pub settings_path: PathBuf,
    /// App version.
    pub version: String,
    /// Computer name.
    pub mac_name: Arc<dyn Fn() -> String + Send + Sync>,
    /// "laptop" or "desktop".
    pub mac_kind: String,
    /// (Screen Recording, Accessibility) granted.
    pub permissions: Arc<dyn Fn() -> (bool, bool) + Send + Sync>,
    /// Login item enabled.
    pub starts_at_login: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Changes start at login for the hub page; `None` where the hub cannot (macOS, whose app
    /// has its own switch).
    pub login_switch: Option<LoginSwitch>,
    /// Lock Screen input helper enabled.
    pub unlock_helper: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Wakes the display.
    pub rouse_display: Arc<dyn Fn() + Send + Sync>,
    /// Active LAN interfaces.
    pub lan_interfaces: Arc<dyn Fn() -> Vec<LanSegment> + Send + Sync>,
    /// IPv4 interfaces of the direct listener.
    pub gate_addresses: Arc<dyn Fn() -> Vec<direct::LanEndpoint> + Send + Sync>,
    /// Main display id.
    pub main_display_id: Arc<dyn Fn() -> u32 + Send + Sync>,
    /// Probes the drop target under a point.
    pub probe: Arc<dyn Fn(f64, f64, u32) -> DropTargetResult + Send + Sync>,
    /// Pastes at a point.
    pub paste_into: Arc<dyn Fn(f64, f64, u32) -> bool + Send + Sync>,
    /// Native file drop.
    pub drop_files: DropFn,
    /// Fields `/api/status` adds about this host (on Linux: the desktop, what the host can
    /// offer, and the screen sharing approval state); empty on macOS.
    pub host_report: Arc<dyn Fn() -> Object + Send + Sync>,
    /// The windows one window can be shared from; `None` where window sharing is not offered.
    pub windows: Option<Arc<dyn WindowSystem>>,
    /// Takes small stills of shareable windows; `None` where that is not offered.
    pub stills: Option<Arc<dyn StillCamera>>,
    /// Blacks out the physical displays for the privacy screen; `None` where that is not
    /// offered.
    pub blackout: Option<Arc<dyn Blackout>>,
}

/// Turns start at login on and off from the hub page.
#[derive(Clone)]
pub struct LoginSwitch {
    /// Why it cannot be changed here, if it cannot (on Linux: no user service installed).
    pub problem: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// Turns it on or off; the error says why that failed.
    pub set: Arc<dyn Fn(bool) -> Result<(), String> + Send + Sync>,
}

/// The live switch of this system.
#[cfg(target_os = "linux")]
fn live_login_switch() -> Option<LoginSwitch> {
    Some(LoginSwitch {
        problem: Arc::new(crate::system::login_problem),
        set: Arc::new(crate::system::set_starts_at_login),
    })
}

/// The live switch of this system.
#[cfg(target_os = "windows")]
fn live_login_switch() -> Option<LoginSwitch> {
    Some(LoginSwitch {
        problem: Arc::new(|| None),
        set: Arc::new(|on| {
            polter_win_system::run::set_starts_at_logon(on).map_err(|e| e.to_string())
        }),
    })
}

/// The macOS app has its own switch.
#[cfg(target_os = "macos")]
fn live_login_switch() -> Option<LoginSwitch> {
    None
}

impl HostSystem {
    /// The live services.
    pub fn live(settings_path: PathBuf) -> HostSystem {
        #[cfg(target_os = "linux")]
        let probe = Arc::new(
            polter_transfer::DropTargetProbe::new().with_paster(Arc::new(
                |x, y, display, terminal| {
                    polter_input::PlatformInputSession::new(display).click_and_paste(x, y, terminal)
                },
            )),
        );
        #[cfg(not(target_os = "linux"))]
        let probe = Arc::new(polter_transfer::DropTargetProbe::new());
        let paste_probe = probe.clone();
        let drag = Arc::new(polter_transfer::NativeFileDrag::new());
        HostSystem {
            settings_path,
            version: crate::system::host_version(),
            mac_name: Arc::new(crate::system::mac_name),
            mac_kind: crate::system::this_mac_kind().to_string(),
            permissions: Arc::new(|| {
                let s = polter_platform::permissions::status();
                (s.screen, s.control)
            }),
            starts_at_login: Arc::new(crate::system::starts_at_login),
            login_switch: live_login_switch(),
            unlock_helper: Arc::new(polter_input::PrivilegedDaemonService::is_enabled),
            rouse_display: Arc::new(polter_platform::power::rouse_display),
            lan_interfaces: Arc::new(wol::lan_segments),
            gate_addresses: Arc::new(direct::interfaces),
            #[cfg(target_os = "macos")]
            main_display_id: Arc::new(|| objc2_core_graphics::CGMainDisplayID()),
            #[cfg(not(target_os = "macos"))]
            main_display_id: Arc::new(|| {
                polter_platform::screen_display_ids()
                    .first()
                    .copied()
                    .unwrap_or(0)
            }),
            probe: Arc::new(move |x, y, d| probe.probe(x, y, d)),
            paste_into: Arc::new(move |x, y, d| paste_probe.paste_at(x, y, d)),
            drop_files: Arc::new(move |files, x, y, d, fallback| {
                let cancel = polter_transfer::CancelToken::new();
                drag.perform_drop_with_fallback(files, x, y, d, &cancel, fallback)
            }),
            #[cfg(target_os = "macos")]
            host_report: Arc::new(Object::new),
            #[cfg(not(target_os = "macos"))]
            host_report: Arc::new(crate::linux::host_report),
            windows: crate::window::live(),
            stills: crate::thumbnail::live(),
            blackout: crate::privacy::live(),
        }
    }
}

/// Mutable host state.
#[derive(Default)]
struct HostState {
    access: Option<TailnetAccess>,
    tailnet_problem: Option<String>,
    screen_problem: Option<String>,
    gate_settings: LanAccess,
    gate_bound: bool,
    gate_problem: Option<String>,
}

/// Applies a direct configuration to the listener.
pub type GateApplier = Arc<dyn Fn(&LanAccess) -> Result<(), String> + Send + Sync>;

/// The host: state, media engine and API handlers.
pub struct Host {
    me: Weak<Host>,
    system: HostSystem,
    main: Arc<dyn MainExecutor>,
    transfer: PlatformTransfer,
    media: StreamHub,
    windows: Option<Arc<WindowShares>>,
    /// The tabs of shared terminal windows.
    tabs: Option<Arc<crate::tabs::TabWatch>>,
    thumbnails: Option<Thumbnails>,
    privacy: Option<Arc<PrivacyScreen>>,
    state: Mutex<HostState>,
    gate_change_lock: Mutex<()>,
    gate_applier: Mutex<Option<GateApplier>>,
    restore_generation: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The engine's services from the app.
pub struct AppEngineHooks;

/// The virtual displays of the main-thread display service, for giving a shared window room.
struct MainRoom {
    main: Arc<dyn MainExecutor>,
}

impl RoomDisplays for MainRoom {
    fn user_display(&self) -> Option<u32> {
        on_main(&*self.main, |s| s.displays.borrow().virtual_id()).flatten()
    }

    fn room_display(&self) -> Option<u32> {
        on_main(&*self.main, |s| s.displays.borrow().room_id()).flatten()
    }

    fn ensure_room(&self, side: u32, hidpi: bool) -> Result<u32, String> {
        on_main(&*self.main, move |s| {
            s.displays
                .borrow_mut()
                .ensure_room(i64::from(side), hidpi)
                .map_err(|e| e.message().to_string())
        })
        .unwrap_or_else(|| Err("Main thread unavailable.".to_string()))
    }

    fn remove_room(&self) {
        on_main(&*self.main, |s| s.displays.borrow_mut().drop_room());
    }

    fn largest_side(&self, hidpi: bool) -> u32 {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let pixels = polter_platform::LARGEST_PIXELS;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let pixels = 0;
        if hidpi {
            pixels / 2
        } else {
            pixels
        }
    }
}

/// Input of one session, and the window it is aimed at.
struct InputAdapter(polter_input::PlatformInputSession, Option<u32>);

impl InputSession for InputAdapter {
    fn handle(&mut self, data: &[u8]) {
        self.0.handle(data);
        #[cfg(not(target_os = "macos"))]
        crate::linux::note_input_problem(self.0.problem());
    }
    fn release_held(&mut self) {
        self.0.release_held();
    }
    fn set_source(&mut self, source: CaptureSource) {
        self.0.set_display(source.display_id());
        if self.1 != source.window_id() {
            let aim = source
                .window_id()
                .zip(crate::window::live())
                .map(|(id, system)| {
                    Box::new(crate::window::WindowAim::new(system, id))
                        as Box<dyn polter_input::WindowTarget>
                });
            self.0.set_window(aim);
        }
        self.1 = source.window_id();
    }
    fn follow_window(&mut self, source: CaptureSource) {
        self.0.set_display(source.display_id());
        if let Some((id, system)) = source.window_id().zip(crate::window::live()) {
            if self.1 != Some(id) {
                let aim = crate::window::WindowAim::new(system, id);
                self.0.follow_window(Box::new(aim));
            }
        }
        self.1 = source.window_id();
    }
}

impl EngineHooks for AppEngineHooks {
    fn keep_awake(&self, active: bool) {
        polter_platform::power::keep_awake(active);
    }

    fn ensure_not_viewed_by(&self, viewer: &ViewerNode, takeover: bool) -> Result<(), MediaError> {
        let Some(node) = viewer
            .data
            .as_ref()
            .and_then(|d| d.downcast_ref::<polter_net::Node>())
        else {
            return Ok(());
        };
        desktops::ensure_not_viewed_by(node, takeover)
            .map_err(|_| MediaError::Message(REVERSE_CONTROL_TEXT.to_string()))
    }

    fn route_to(&self, viewer_id: &str) -> Option<String> {
        tailnet::route_to(viewer_id)
    }

    fn make_input_session(&self, source: CaptureSource) -> Box<dyn InputSession> {
        let mut input = InputAdapter(
            polter_input::PlatformInputSession::new(source.display_id()),
            None,
        );
        input.set_source(source);
        Box::new(input)
    }
}

fn stats_json(map: &polter_media::StatsMap) -> Object {
    map.iter()
        .map(|(k, v)| {
            let value = match v {
                polter_media::Value::Bool(b) => Value::from(*b),
                polter_media::Value::Int(i) => Value::from(*i),
                polter_media::Value::Double(d) => Value::from(*d),
                polter_media::Value::Str(s) => Value::from(s.as_str()),
            };
            (k.clone(), value)
        })
        .collect()
}

fn decode(body: &[u8]) -> HostResult<Object> {
    Ok(polter_net::decode_object(body)?)
}

fn parts(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// `{"current": <version>, "state": "idle"}`: there is never an update to offer.
pub fn update_payload(version: &str) -> Object {
    polter_json::object! { "current" => version, "state" => "idle" }
}

impl Host {
    /// Creates the host. `main` runs jobs on the thread that owns the pasteboard sync and the
    /// displays; `backend` is the media transport.
    pub fn new(
        system: HostSystem,
        main: Arc<dyn MainExecutor>,
        transfer: PlatformTransfer,
        backend: Arc<dyn MediaTransportBackend>,
        hooks: Arc<dyn EngineHooks>,
    ) -> Arc<Host> {
        let gate_settings = polter_net::settings::read_direct(&system.settings_path);
        let media = StreamHub::new(
            backend,
            hooks,
            EngineConfig {
                trace_dir: None,
                benchmark_fixed_rate: false,
                activity_reason: format!("{} remote session", polter_brand::APP_NAME),
            },
        );
        // Room on a virtual display: macOS, and Linux desktops that make virtual displays.
        let room = cfg!(any(target_os = "macos", target_os = "linux"))
            .then(|| Arc::new(MainRoom { main: main.clone() }) as Arc<dyn RoomDisplays>);
        let windows = system
            .windows
            .clone()
            .map(|windows| WindowShares::with_room(windows, crate::window::RESTORE_GRACE, room));
        if let Some(shares) = &windows {
            let released = shares.clone();
            media.set_on_window_released(Some(Arc::new(move |window| {
                released.release(window);
                #[cfg(target_os = "linux")]
                crate::window_portal::release_later(
                    window,
                    Arc::downgrade(&released),
                    crate::window::RESTORE_GRACE,
                );
            })));
            let moved = shares.clone();
            media.set_on_window_moved(Some(Arc::new(move |from, to| moved.moved(from, to))));
            let follower = shares.clone();
            media.set_window_follower(Some(Arc::new(move |window| follower.lookup(window))));
            // Under the lock screen or screen saver a shared window gives way to its display.
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            media.set_screen_cover_probe(Some(Arc::new(polter_platform::screen_covered)));
        }
        let tabs = windows
            .as_ref()
            .map(|shares| host_tabs::tab_watch(shares, &media));
        // Stills are of windows that could be shared, so only where windows can be shared.
        let thumbnails = system
            .stills
            .clone()
            .filter(|_| windows.is_some())
            .map(|camera| {
                Thumbnails::new(
                    camera,
                    crate::thumbnail::STILL_WAIT,
                    crate::thumbnail::STILL_KEPT,
                )
            });
        let privacy = system.blackout.clone().map(|blackout| {
            let sessions = media.clone();
            PrivacyScreen::new(
                blackout,
                Box::new(move |id| sessions.session_source(id).is_some()),
                crate::privacy::TICK,
            )
        });
        let host = Arc::new_cyclic(|me: &Weak<Host>| Host {
            me: me.clone(),
            system,
            main,
            transfer,
            media,
            windows,
            tabs,
            thumbnails,
            privacy,
            state: Mutex::new(HostState {
                gate_settings,
                ..HostState::default()
            }),
            gate_change_lock: Mutex::new(()),
            gate_applier: Mutex::new(None),
            restore_generation: AtomicU64::new(0),
        });
        let weak = host.me.clone();
        host.media
            .set_on_all_sessions_closed(Some(Arc::new(move || {
                if let Some(host) = weak.upgrade() {
                    host.restore_modes_later();
                }
            })));
        let main = host.main.clone();
        let privacy = host.privacy.clone();
        host.media
            .set_on_session_count_changed(Some(Arc::new(move |count| {
                main.post(Box::new(move |s| s.clipboard.set_watching(count > 0)));
                if let Some(privacy) = &privacy {
                    privacy.forget_ended();
                }
            })));
        let engine = host.media.clone();
        host.main.post(Box::new(move |s| {
            s.clipboard
                .set_on_clipboard_event(Some(Box::new(move |json: &str| {
                    engine.broadcast(json);
                })));
        }));
        host
    }

    /// The media engine.
    pub fn media(&self) -> &StreamHub {
        &self.media
    }

    /// The system services.
    pub fn system(&self) -> &HostSystem {
        &self.system
    }

    /// The main-thread executor.
    pub fn main(&self) -> &Arc<dyn MainExecutor> {
        &self.main
    }

    /// Puts every window fitted for a viewer back as it was (the host is quitting).
    pub fn restore_windows(&self) {
        if let Some(shares) = &self.windows {
            shares.restore_all();
        }
    }

    /// Lights the displays up if the privacy screen darkened them (the host is quitting).
    pub fn lift_privacy_screen(&self) {
        if let Some(privacy) = &self.privacy {
            privacy.release();
        }
    }

    fn window_shares(&self) -> HostResult<&Arc<WindowShares>> {
        self.windows
            .as_ref()
            .ok_or_else(|| HostError::new("Window sharing is not available on this computer.", 404))
    }

    /// Starts sharing window `id` for a session (or, with `refit`, fits the window the session
    /// shares already); 404 when it is not open.
    /// `room` lets the window go to a virtual display when it needs more room than its own
    /// display has.
    fn take_window(
        &self,
        id: u32,
        fit: Option<(f64, f64)>,
        room: bool,
        refit: bool,
    ) -> HostResult<WindowReport> {
        let shares = self.window_shares()?;
        let report = if refit {
            shares.refit_with(id, fit, room)
        } else {
            shares.share_with(id, fit, room)
        };
        report.ok_or_else(window_gone)
    }

    /// The API id of display `display` (the id `/api/status` lists it under).
    fn display_key(&self, display: u32) -> HostResult<Option<String>> {
        self.run_main(move |s| {
            let displays = s.displays.borrow();
            displays
                .list()
                .into_iter()
                .find(|row| displays.resolve(&row.id) == Some(display))
                .map(|row| row.id)
        })
    }

    /// Maps `(x, y)` relative to a shared window onto the display under it. A `window` that no
    /// session shares leaves the point relative to `display`, as before window sharing; a
    /// shared window that is gone is a 404.
    fn window_point(
        &self,
        window: Option<u32>,
        x: f64,
        y: f64,
        display: Option<String>,
    ) -> HostResult<(f64, f64, u32)> {
        let shared = window
            .zip(self.windows.as_ref())
            .filter(|(id, s)| s.is_shared(*id));
        let Some((id, shares)) = shared else {
            return Ok((x, y, self.display_or_main(display)?));
        };
        let system = shares.system();
        let found = shares.current(id).ok_or_else(window_gone)?;
        let bounds = system
            .display_bounds(found.display)
            .ok_or_else(window_gone)?;
        let (x, y) = bounds
            .normalize(found.frame.point_at(x, y))
            .ok_or_else(window_gone)?;
        Ok((x, y, found.display))
    }

    fn restore_modes_later(&self) {
        let generation = self.restore_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let weak = self.me.clone();
        std::thread::spawn(move || {
            std::thread::sleep(DISPLAY_RESTORE_DELAY);
            let Some(host) = weak.upgrade() else { return };
            if host.restore_generation.load(Ordering::SeqCst) != generation
                || host.media.live_sessions() != 0
            {
                return;
            }
            host.main.post(Box::new(|s| {
                s.displays.borrow_mut().revert_physical();
            }));
        });
    }

    /// Tailscale access.
    pub fn access(&self) -> Option<TailnetAccess> {
        lock(&self.state).access.clone()
    }

    /// Replaces Tailscale access.
    pub fn set_access(&self, access: Option<TailnetAccess>) {
        lock(&self.state).access = access;
    }

    /// Tailscale setup error.
    pub fn tailnet_problem(&self) -> Option<String> {
        lock(&self.state).tailnet_problem.clone()
    }

    /// Sets the Tailscale setup error.
    pub fn set_tailnet_problem(&self, error: Option<String>) {
        lock(&self.state).tailnet_problem = error;
    }

    /// Virtual display error.
    pub fn screen_problem(&self) -> Option<String> {
        lock(&self.state).screen_problem.clone()
    }

    /// Sets the virtual display error.
    pub fn set_screen_problem(&self, error: Option<String>) {
        lock(&self.state).screen_problem = error;
    }

    /// Direct network settings.
    pub fn gate_settings(&self) -> LanAccess {
        lock(&self.state).gate_settings.clone()
    }

    /// Direct network error.
    pub fn gate_problem(&self) -> Option<String> {
        lock(&self.state).gate_problem.clone()
    }

    /// Sets how a direct configuration reaches the listener.
    pub fn set_gate_applier(&self, applier: Option<GateApplier>) {
        *lock(&self.gate_applier) = applier;
    }

    /// Computer name.
    pub fn mac_name(&self) -> String {
        (self.system.mac_name)()
    }

    fn run_main<R: Send + 'static>(
        &self,
        f: impl FnOnce(&crate::main_thread::MainServices) -> R + Send + 'static,
    ) -> HostResult<R> {
        on_main(&*self.main, f).ok_or_else(|| HostError::new("Main thread unavailable.", 500))
    }

    fn resolve_display(&self, id: String) -> HostResult<Option<u32>> {
        self.run_main(move |s| s.displays.borrow().resolve(&id))
    }

    /// Changes the direct settings (one change at a time): validates the port, rotates the
    /// token when asked or when enabling without one, applies it to the listener, saves it
    /// (reverting the listener when saving fails) and ends direct viewers when access ends.
    pub fn change_gate(
        &self,
        enabled: Option<bool>,
        port: Option<u16>,
        renew_token: bool,
    ) -> HostResult<LanAccess> {
        let _serial = lock(&self.gate_change_lock);
        let current = self.gate_settings();
        let mut next = current.clone();
        if let Some(enabled) = enabled {
            next.enabled = enabled;
        }
        let result = (|| {
            if let Some(port) = port {
                if port < 1024 || port == tailnet::LOOPBACK_PORT || port == tailnet::TAILNET_PORT {
                    return Err(HostError::new(
                        "Choose a direct port from 1024 to 65535, other than 7443 and 17581.",
                        400,
                    ));
                }
                next.port = port;
            }
            if renew_token || (next.enabled && next.token.is_empty()) {
                next.token = LanAccess::fresh_token().map_err(|e| {
                    HostError::new(
                        format!(
                            "No access token could be made: {}",
                            crate::main_thread::io_text(&e)
                        ),
                        500,
                    )
                })?;
            }
            let applier = lock(&self.gate_applier).clone();
            if let Some(apply) = &applier {
                apply(&next).map_err(|e| HostError::new(e, 500))?;
            }
            if let Err(e) = polter_net::settings::write_direct(&next, &self.system.settings_path) {
                if let Some(apply) = &applier {
                    let _ = apply(&current);
                }
                return Err(HostError::new(crate::main_thread::io_text(&e), 500));
            }
            if !next.enabled || next.token != current.token {
                self.media.drop_gate_viewers();
            }
            Ok(())
        })();
        let mut st = lock(&self.state);
        match result {
            Ok(()) => {
                st.gate_bound = next.enabled;
                st.gate_settings = next.clone();
                st.gate_problem = None;
                Ok(next)
            }
            Err(e) => {
                st.gate_problem = Some(e.message.clone());
                Err(e)
            }
        }
    }

    /// The `direct` object of `/api/status` and `/api/direct`.
    pub fn gate_report(&self, include_token: bool) -> Object {
        let ifaces = (self.system.gate_addresses)();
        let (config, listening, error) = {
            let st = lock(&self.state);
            (
                st.gate_settings.clone(),
                st.gate_bound,
                st.gate_problem.clone(),
            )
        };
        let with_token = include_token && !config.token.is_empty();
        let addresses: Vec<Value> = ifaces
            .iter()
            .map(|i| {
                let mut row = polter_json::object! {
                    "interface" => i.name.as_str(),
                    "address" => i.address.as_str(),
                    "label" => i.label.as_str(),
                    "url" => direct::origin_url(&i.address, config.port),
                };
                if with_token {
                    row.insert(
                        "shareUrl",
                        direct::invite_url(&i.address, config.port, &config.token),
                    );
                }
                Value::Object(row)
            })
            .collect();
        let mut payload = polter_json::object! {
            "enabled" => config.enabled,
            "listening" => listening,
            "port" => config.port,
            "addresses" => Value::Array(addresses),
        };
        if let Some(error) = error {
            payload.insert("error", error);
        }
        if with_token {
            payload.insert("token", config.token.as_str());
            let urls: Vec<Value> = ifaces
                .iter()
                .map(|i| Value::from(direct::invite_url(&i.address, config.port, &config.token)))
                .collect();
            payload.insert("urls", Value::Array(urls));
        }
        payload
    }

    /// Answers one API request.
    pub fn handle(&self, req: ApiCall) -> Response {
        if req.method == "GET" && req.path == "/api/qr" {
            return match qr_image(&req) {
                Ok(svg) => Response::with_type(
                    200,
                    "image/svg+xml",
                    svg.into_bytes(),
                    &[("Cache-Control", "no-store")],
                ),
                Err(e) => e.response(),
            };
        }
        if let Some(window) = thumbnail_window(&req) {
            return match self.window_thumbnail(window, &req) {
                Ok(jpeg) => {
                    Response::with_type(200, "image/jpeg", jpeg, &[("Cache-Control", "no-store")])
                }
                Err(e) => e.response(),
            };
        }
        match self.dispatch(&req) {
            Ok(value) => json_response(value, 200, &[]),
            Err(e) => e.response(),
        }
    }

    /// Finds the endpoint for the call: fixed paths first, then the per-session and
    /// per-display families.
    fn dispatch(&self, req: &ApiCall) -> HostResult<Object> {
        let (method, path) = (req.method.as_str(), req.path.as_str());
        if let Some((_, _, endpoint)) = ENDPOINTS
            .iter()
            .find(|(verb, fixed, _)| *verb == method && *fixed == path)
        {
            return endpoint(self, req);
        }
        if let Some(tail) = path.strip_prefix(SESSIONS_PREFIX) {
            match method {
                "POST" => return self.session_action(req),
                "GET" if tail.ends_with("/stats") => return self.session_stats(path),
                "DELETE" => {
                    self.media.close(tail);
                    return Ok(Object::new());
                }
                _ => {}
            }
        }
        if let Some(tail) = path.strip_prefix(DISPLAYS_PREFIX) {
            match method {
                "POST" if tail.ends_with("/mode") => return self.display_mode(req),
                "DELETE" => return self.remove_display(tail.to_string()),
                _ => {}
            }
        }
        Err(HostError::new("No such API endpoint.", 404))
    }

    fn describe_device(&self, req: &ApiCall) -> HostResult<Object> {
        let mut device = polter_json::object! {
            "service" => desktops::SERVICE_ID,
            "name" => self.mac_name(),
            "deviceType" => self.system.mac_kind.as_str(),
            "viewing" => self.media.is_watched_from(req.client_ip.as_deref()),
        };
        if !req.direct {
            device.insert("lan", lan_json(&(self.system.lan_interfaces)()));
        }
        Ok(device)
    }

    fn viewing_state(&self, req: &ApiCall) -> HostResult<Object> {
        Ok(polter_json::object! {
            "viewing" => self.media.is_watched_from(req.client_ip.as_deref()),
        })
    }

    fn stop_viewing(&self, req: &ApiCall) -> HostResult<Object> {
        self.media.drop_viewers(req.client_ip.as_deref());
        Ok(polter_json::object! { "viewing" => false })
    }

    fn check_update(&self, req: &ApiCall) -> HostResult<Object> {
        local_only(req)?;
        Ok(polter_json::object! {
            "ok" => true,
            "update" => update_payload(&self.system.version),
        })
    }

    fn install_update(&self, _req: &ApiCall) -> HostResult<Object> {
        Err(HostError::new("There is no update to install.", 409))
    }

    fn configure_gate(&self, req: &ApiCall) -> HostResult<Object> {
        local_only(req)?;
        let wanted = decode(&req.body)?;
        let enabled = wanted.opt_bool("enabled")?;
        let renew = wanted.opt_bool("rotateToken")? == Some(true);
        let port = wanted
            .opt_int("port")?
            .map(|port| {
                u16::try_from(port)
                    .ok()
                    .filter(|port| *port >= 1024)
                    .ok_or_else(|| HostError::new("Choose a direct port from 1024 to 65535.", 400))
            })
            .transpose()?;
        self.change_gate(enabled, port, renew)?;
        Ok(self.gate_report(true))
    }

    /// Answers an offer and keeps the reason of a failed one for `/api/status`.
    fn answer_offer(&self, req: &ApiCall) -> HostResult<Object> {
        self.offer(req).inspect_err(|e| {
            let reason = if e.code.is_some() {
                REVERSE_CONTROL_TEXT.to_string()
            } else {
                e.message.clone()
            };
            self.media.set_last_session_error(Some(reason));
        })
    }

    fn session_stats(&self, path: &str) -> HostResult<Object> {
        let closed = || HostError::new("The session has ended.", 404);
        let [_, _, session, _] = parts(path)[..] else {
            return Err(closed());
        };
        self.media
            .stats(session)
            .map(|stats| stats_json(&stats))
            .ok_or_else(closed)
    }

    fn read_clipboard(&self, _req: &ApiCall) -> HostResult<Object> {
        let text = self.run_main(|s| s.clipboard.clipboard_text())?;
        Ok(polter_json::object! { "text" => text })
    }

    fn add_display(&self, req: &ApiCall) -> HostResult<Object> {
        let wanted = decode(&req.body)?;
        let (Some(width), Some(height), Some(hidpi)) = (
            wanted.int("width"),
            wanted.int("height"),
            wanted.bool("hiDPI"),
        ) else {
            return Err(HostError::new("Send width, height and hiDPI.", 400));
        };
        self.run_main(move |s| s.displays.borrow_mut().ensure_virtual(width, height, hidpi))??;
        self.set_screen_problem(None);
        self.run_main(|s| {
            let displays = s.displays.borrow();
            displays.resolve("virtual").and_then(|id| displays.row(id))
        })?
        .map(|row| display_row_json(&row))
        .ok_or_else(|| HostError::new("The virtual display is not available.", 500))
    }

    fn remove_display(&self, id: String) -> HostResult<Object> {
        self.run_main(move |s| {
            let mut displays = s.displays.borrow_mut();
            if !displays
                .list()
                .iter()
                .any(|row| row.synthetic && row.id == id)
            {
                return Err(HostError::new("There is no virtual display.", 404));
            }
            displays.drop_virtual().map_err(HostError::from)
        })??;
        Ok(Object::new())
    }

    fn status(&self, req: &ApiCall) -> HostResult<Object> {
        let (screen, control) = (self.system.permissions)();
        let my_lans = (self.system.lan_interfaces)();
        let (access, tailnet_problem, screen_problem) = {
            let st = lock(&self.state);
            (
                st.access.clone(),
                st.tailnet_problem.clone(),
                st.screen_problem.clone(),
            )
        };
        let is_this_mac = req.local
            || (!req.direct
                && req.client_ip.as_ref().is_some_and(|ip| {
                    access
                        .as_ref()
                        .is_some_and(|a| a.addresses.iter().any(|x| x == ip))
                }));
        let summaries: Vec<Value> = self
            .media
            .session_reports()
            .iter()
            .map(|s| Value::Object(stats_json(s)))
            .collect();
        let displays = self.run_main(|s| s.displays.borrow().list())?;
        let displays: Vec<Value> = displays
            .iter()
            .map(|r| Value::Object(display_row_json(r)))
            .collect();
        let codecs: Vec<Value> = self
            .media
            .supported_codecs()
            .into_iter()
            .map(Value::from)
            .collect();
        let colours: Vec<Value> = self
            .media
            .supported_colours()
            .into_iter()
            .map(Value::from)
            .collect();
        let mut status = polter_json::object! {
            "name" => self.mac_name(),
            "platform" => PLATFORM,
            "url" => access.as_ref().map(|a| a.url.clone()),
            "sameDevice" => is_this_mac,
            "networkError" => tailnet_problem,
            "displayError" => screen_problem,
            "screenRecording" => screen,
            "accessibility" => control,
            "launchAtLogin" => (self.system.starts_at_login)(),
            "connections" => self.media.live_sessions(),
            "sessions" => Value::Array(summaries),
            "displays" => Value::Array(displays),
            "codecs" => Value::Array(codecs),
            "colours" => Value::Array(colours),
            "windowSharing" => self.windows.is_some(),
            "windowRoom" => self.windows.as_ref().is_some_and(|w| w.offers_room()),
            "windowPicker" => self.windows.as_ref().is_some_and(|w| w.system().picks_at_computer()),
            "privacyScreen" => self.privacy.is_some(),
            "localSettings" => req.local,
            "update" => update_payload(&self.system.version),
            "direct" => self.gate_report(req.local),
            "lan" => lan_json(&my_lans),
        };
        if self.thumbnails.is_some() {
            status.insert("windowThumbnails", true);
        }
        if !req.direct {
            let wakeable = self.wakeable_report(&my_lans, access.as_ref());
            if !wakeable.is_empty() {
                status.insert("wakeablePeers", Value::Array(wakeable));
            }
        }
        if let Some(error) = self.media.latest_failure() {
            status.insert("lastSessionError", error);
        }
        for (key, value) in (self.system.host_report)() {
            status.insert(key, value);
        }
        Ok(status)
    }

    fn wake(&self, req: &ApiCall) -> HostResult<Object> {
        if req.direct {
            return Err(HostError::new(
                "This needs a connection over the tailnet.",
                403,
            ));
        }
        let body = decode(&req.body)?;
        // Only this Mac may wake a peer by name; other callers pass the MAC address.
        let wake_query = if req.local {
            body.opt_string("peer")?.filter(|query| !query.is_empty())
        } else {
            None
        };
        let sent = match wake_query {
            Some(query) => self.wake_named(&query)?,
            None => {
                let Some(mac) = body.str("mac").and_then(wol::canonical_mac) else {
                    return Err(HostError::new(
                        "A MAC address looks like XX:XX:XX:XX:XX:XX.",
                        400,
                    ));
                };
                let broadcast = body.opt_string("broadcast")?;
                self.wake_mac(mac, broadcast.as_deref())?
            }
        };
        Ok(polter_json::object! {
            "ok" => true,
            "mac" => sent.mac,
            "via" => sent.via,
            "relayed" => sent.relayed,
        })
    }

    /// Sends the magic packet for `mac` from this Mac.
    fn wake_mac(&self, mac: String, broadcast: Option<&str>) -> HostResult<WakeOutcome> {
        wol::send_wake_frame(&mac, broadcast, None)?;
        Ok(WakeOutcome {
            mac,
            via: self.mac_name(),
            relayed: false,
        })
    }

    /// Wakes the cached peer called `query`, through a relay when it sits on another subnet;
    /// `query` may also be a bare MAC address.
    fn wake_named(&self, query: &str) -> HostResult<WakeOutcome> {
        let cached = wol::cached_record(query, &self.system.settings_path);
        let targets = wol::segments_for(query, cached.as_ref());
        if targets.is_empty() {
            return match wol::canonical_mac(query) {
                Some(mac) => self.wake_mac(mac, None),
                None => Err(HostError::new(
                    format!("No cached MAC address found for '{query}'."),
                    404,
                )),
            };
        }
        let my_lans = (self.system.lan_interfaces)();
        let on_my_subnet = targets
            .iter()
            .any(|nic| wol::in_subnet(&my_lans, Some(&nic.subnet), Some(&nic.ip)));
        let relays = if on_my_subnet {
            Vec::new()
        } else {
            let nodes = self.access().map(|access| access.peers);
            desktops::discover(&HashMap::new(), nodes, &self.system.settings_path, None)
                .unwrap_or_default()
        };
        let sender = self.mac_name();
        let mut context = WakeContext::new(&relays, &sender);
        context.own_segments = Some(&my_lans);
        Ok(wol::wake_segments(&targets, None, &context)?)
    }

    /// The windows that can be shared, front to back: the first row of an app is its front
    /// window. `appId` names the app across restarts (window ids do not last), when known.
    fn list_windows(&self, _req: &ApiCall) -> HostResult<Object> {
        let system = self.window_shares()?.system();
        let windows = system.list();
        let mut keys: HashMap<u32, Option<String>> = HashMap::new();
        let mut app_ids: HashMap<i32, Option<String>> = HashMap::new();
        let mut rows = Vec::new();
        for window in windows {
            let key = match keys.get(&window.display) {
                Some(key) => key.clone(),
                None => {
                    let key = self.display_key(window.display)?;
                    keys.insert(window.display, key.clone());
                    key
                }
            };
            let mut row = polter_json::object! {
                "id" => window.id.to_string(),
                "app" => window.app.as_str(),
                "title" => window.title.as_str(),
                "width" => window.frame.width.round() as i64,
                "height" => window.frame.height.round() as i64,
            };
            if let Some(key) = key {
                row.insert("displayId", key);
            }
            // One process is one app; an unknown owner (pid 0, an X11 window without
            // `_NET_WM_PID`) is asked about each window on its own.
            let app_id = match window.pid {
                0 => system.app_id(&window),
                pid => app_ids
                    .entry(pid)
                    .or_insert_with(|| system.app_id(&window))
                    .clone(),
            };
            if let Some(app_id) = app_id {
                row.insert("appId", app_id.as_str());
            }
            rows.push(Value::Object(row));
        }
        Ok(polter_json::object! { "windows" => Value::Array(rows) })
    }

    /// Asks the user at the computer to pick a window in the desktop's own dialog (GNOME and
    /// KDE Plasma, which give no window list), and answers once they did: `{"window":{...}}`
    /// to share like a listed one. 403 when refused, 408 when nobody answered, 409 while
    /// another pick is asking, 404 where windows are not picked at the computer.
    fn pick_window(&self, _req: &ApiCall) -> HostResult<Object> {
        let shares = self.window_shares()?;
        if !shares.system().picks_at_computer() {
            return Err(HostError::new(
                "Windows are not picked at the computer here.",
                404,
            ));
        }
        #[cfg(target_os = "linux")]
        {
            use polter_portal::Error;
            let picked = crate::window_portal::pick(shares).map_err(|e| {
                let status = match &e {
                    Error::Denied => 403,
                    Error::NotApproved => 408,
                    Error::Portal(why) if why.contains("already showing") => 409,
                    _ => 503,
                };
                HostError::new(e.to_string(), status)
            })?;
            let window = shares.system().window(picked.id).ok_or_else(window_gone)?;
            Ok(polter_json::object! {
                "window" => polter_json::object! {
                    "id" => picked.id.to_string(),
                    "app" => window.app.as_str(),
                    "title" => window.title.as_str(),
                    "width" => window.frame.width.round() as i64,
                    "height" => window.frame.height.round() as i64,
                    "picked" => true,
                    "viewOnly" => !picked.controllable,
                },
            })
        }
        #[cfg(not(target_os = "linux"))]
        Err(window_gone())
    }

    /// A JPEG of one window `/api/windows` lists (`raw` is the id in the path): 404 when it is
    /// not listed or gone, 503 without Screen Recording or when no still came in time.
    fn window_thumbnail(&self, raw: &str, req: &ApiCall) -> HostResult<Vec<u8>> {
        let gone = || HostError::new("That window is not open.", 404);
        let Some(thumbnails) = &self.thumbnails else {
            return Err(HostError::new(
                "Window pictures are not available on this computer.",
                404,
            ));
        };
        let id: u32 = raw.parse().map_err(|_| gone())?;
        // Only what could be shared: never this app's own windows or system surfaces.
        if !self
            .window_shares()?
            .system()
            .list()
            .iter()
            .any(|w| w.id == id)
        {
            return Err(gone());
        }
        let unavailable = || HostError::new("No picture of that window could be taken.", 503);
        if !(self.system.permissions)().0 {
            return Err(unavailable());
        }
        let width = crate::thumbnail::still_width(req.query.get("width").map(String::as_str));
        match thumbnails.still(id, width) {
            Ok(jpeg) => Ok(jpeg.to_vec()),
            Err(StillError::Gone) => Err(gone()),
            Err(StillError::Unavailable) => Err(unavailable()),
        }
    }

    fn offer(&self, req: &ApiCall) -> HostResult<Object> {
        (self.system.rouse_display)();
        let o = decode(&req.body)?;
        let (Some(sdp), Some(wanted_display), Some(fps), Some(audio)) = (
            o.str("sdp").map(str::to_string),
            o.str("displayID").map(str::to_string),
            o.int("fps"),
            o.bool("audio"),
        ) else {
            return Err(HostError::new("The offer could not be read.", 400));
        };
        let Some(display) = self.resolve_display(wanted_display)? else {
            return Err(HostError::new("That display is not available.", 404));
        };
        require_frame_rate(Some(fps))?;
        let mut request = AnswerRequest::new(sdp, display, fps, Vec::new());
        request.audio = audio;
        request.direct = req.direct;
        request.max_bitrate_mbps = o.opt_int("maxBitrateMbps")?;
        request.show_cursor = o.opt_bool("showCursor")? == Some(true);
        request.priority = read_priority(&o).unwrap_or_default();
        request.colour = read_colour(&o).unwrap_or_default();
        request.codec = o.opt_string("codec")?;
        request.preferred_codec = o.opt_string("preferredCodec")?;
        request.hevc_level = o
            .opt_int("hevcLevel")?
            .filter(|level| CaptureLimits::hevc_level(*level).is_some());
        request.max_capture_size = read_size_limit(&o)?;
        request.trace = o.opt_bool("trace")? == Some(true);
        request.take_over = o.opt_bool("switchDirection")? == Some(true) && !req.direct;
        let window = match o.contains_key("windowId") {
            true => Some(read_window_id(o.get("windowId")).ok_or_else(window_gone)?),
            false => None,
        };
        if window.is_some() {
            self.window_shares()?;
        }
        if req.direct {
            request.local_ips = self.gate_host_ips(req)?;
        } else {
            let link = self.tailnet_link(req.client_ip.as_deref())?;
            let node = link.viewer;
            request.local_ips = link.own_ips;
            request.viewer = Some(ViewerNode {
                id: node.id.clone(),
                ips: node.ips.clone(),
                data: Some(Arc::new(node)),
            });
        }
        // Fitted only once the viewer is known to be allowed in; from here the engine
        // releases the window whatever happens.
        let shared = match window {
            Some(id) => Some(self.take_window(id, read_fit(&o), read_room(&o), false)?),
            None => None,
        };
        request.window_id = shared.as_ref().map(|shared| shared.window.id);
        let (session, answer) = self.media.answer(request).map_err(window_error)?;
        let mut reply = polter_json::object! { "sessionID" => session.as_str(), "sdp" => answer };
        if let Some(shared) = shared {
            let mut window =
                crate::window::report_json(self.window_shares()?.system().as_ref(), &shared);
            self.watch_tabs(&session, &shared, &mut window);
            reply.insert("window", window);
        }
        Ok(reply)
    }

    /// The addresses a gate viewer reaches this host on, once its token is confirmed current:
    /// those `POLTER_RTC_ADVERTISE` names, else the detected one.
    fn gate_host_ips(&self, req: &ApiCall) -> HostResult<Vec<String>> {
        let settings = self.gate_settings();
        if !settings.enabled || req.gate_token.as_deref() != Some(settings.token.as_str()) {
            return Err(HostError::new("This direct link is no longer valid.", 401));
        }
        if let Some(ips) = advertise_override() {
            return Ok(ips.to_vec());
        }
        direct::advertised_ip(req.host_header.as_deref(), req.client_ip.as_deref())
            .map(|ip| vec![ip])
            .ok_or_else(|| {
                HostError::new(
                    "Direct Network needs a network interface with an IPv4 address.",
                    500,
                )
            })
    }

    /// The tailnet link to the viewer at `viewer_ip`: the cached one, or a fresh lookup.
    fn tailnet_link(&self, viewer_ip: Option<&str>) -> HostResult<tailnet::Link> {
        let cached = match self.access() {
            Some(access) => access.link_from_cache(viewer_ip)?,
            None => None,
        };
        match cached {
            Some(link) => Ok(link),
            None => Ok(tailnet::link(viewer_ip)?),
        }
    }

    fn session_action(&self, req: &ApiCall) -> HostResult<Object> {
        let closed = || HostError::new("The session has ended.", 404);
        let [_, _, session, action] = parts(&req.path)[..] else {
            return Err(HostError::new("No such API endpoint.", 404));
        };
        let body = decode(&req.body)?;
        if action == "privacy" {
            return self.session_privacy(session, &body);
        }
        if action == "tab" {
            return self.session_tab(session, &body);
        }
        // Read before a window is taken for the switch, so that a bad field leaves it alone.
        let settings = if action == "audio" {
            None
        } else {
            let fps = body.opt_int("fps")?;
            require_frame_rate(fps)?;
            Some((
                body.opt_int("maxBitrateMbps")?,
                body.opt_bool("updateBitrate")? == Some(true),
                fps,
                body.opt_bool("showCursor")?,
            ))
        };
        let size_limit = match action {
            "stream" => read_size_limit(&body)?,
            _ => None,
        };
        let priority = match action {
            "audio" => None,
            _ => read_priority(&body),
        };
        let mut shared = None;
        let screen = match action {
            "audio" => {
                let Some(sdp) = body.str("sdp") else {
                    return Err(HostError::new("The audio offer could not be read.", 400));
                };
                let answer = self.media.add_audio(session, sdp)?.ok_or_else(closed)?;
                return Ok(polter_json::object! { "sdp" => answer });
            }
            "stream" => None,
            "display" if body.contains_key("windowId") => {
                let asked = read_window_id(body.get("windowId")).ok_or_else(window_gone)?;
                let shares = self.window_shares()?;
                // A tab switched to since is followed first, and the viewer told with `moved`
                // before this answer.
                let current = self.media.follow_window(session).ok_or_else(closed)?;
                let fallback = match body.opt_string("displayId")? {
                    Some(key) => self.resolve_display(key)?,
                    None => None,
                };
                let display = fallback.unwrap_or(current.display_id());
                let id = shares.resolve(asked);
                let window = match current.window_id() {
                    // The session's window, or an earlier tab of it: refit what it shows now.
                    Some(now) if now == id || now == asked => {
                        // A viewer that refreshes its picture wants the window in front
                        // again, as when it was first shared.
                        if body.opt_bool("raise")? == Some(true) {
                            if let Some(window) = shares.current(now) {
                                shares.system().raise(&window);
                            }
                        }
                        let report =
                            self.take_window(now, read_fit(&body), read_room(&body), true)?;
                        let now = self
                            .media
                            .follow_window(session)
                            .and_then(|source| source.window_id())
                            .unwrap_or(now);
                        shared = Some(report);
                        now
                    }
                    _ => {
                        let report =
                            self.take_window(id, read_fit(&body), read_room(&body), false)?;
                        let id = report.window.id;
                        shared = Some(report);
                        id
                    }
                };
                Some(CaptureSource::Window { window, display })
            }
            "display" => {
                let found = match body.opt_string("displayId")? {
                    Some(id) => self.resolve_display(id)?,
                    None => None,
                };
                Some(CaptureSource::Display(
                    found.ok_or_else(|| HostError::new("No such display.", 404))?,
                ))
            }
            _ => return Err(HostError::new("No such API endpoint.", 404)),
        };
        let (bitrate_cap, apply_bitrate, fps, cursor) = settings.unwrap_or_default();
        let alive = match screen {
            Some(source) => self
                .media
                .switch_source(session, source, bitrate_cap, apply_bitrate, fps, cursor)
                .map_err(window_error)?,
            None => self
                .media
                .update_stream(session, bitrate_cap, apply_bitrate, fps, cursor)?,
        };
        if !alive {
            return Err(closed());
        }
        if let Some(priority) = priority {
            if !self.media.set_content_priority(session, priority) {
                return Err(closed());
            }
        }
        if let Some(size_limit) = size_limit {
            if !self.media.set_size_limit(session, size_limit)? {
                return Err(closed());
            }
        }
        let mut reply = Object::new();
        if let Some(shared) = shared {
            let mut window =
                crate::window::report_json(self.window_shares()?.system().as_ref(), &shared);
            self.watch_tabs(session, &shared, &mut window);
            reply.insert("window", window);
        }
        Ok(reply)
    }

    /// Turns the privacy screen on or off for a live session: `{"on": true|false}`.
    fn session_privacy(&self, session: &str, body: &Object) -> HostResult<Object> {
        let Some(privacy) = &self.privacy else {
            return Err(HostError::new("This computer cannot hide its screen.", 404));
        };
        let Some(on) = body.bool("on") else {
            return Err(HostError::new("Send on as true or false.", 400));
        };
        if self.media.session_source(session).is_none() {
            return Err(HostError::new("The session has ended.", 404));
        }
        privacy.set(session, on);
        Ok(polter_json::object! { "on" => on })
    }

    fn drop_target(&self, req: &ApiCall) -> HostResult<Object> {
        let (x, y, display, window) = if req.method == "POST" {
            let payload = decode(&req.body)?;
            (
                payload.double("x"),
                payload.double("y"),
                payload.str("display").map(str::to_string),
                read_window_id(payload.get("windowId")),
            )
        } else {
            (
                req.query.get("x").and_then(|v| parse_double(v)),
                req.query.get("y").and_then(|v| parse_double(v)),
                req.query.get("display").cloned(),
                req.query
                    .get("windowId")
                    .and_then(|v| v.trim().parse::<u32>().ok()),
            )
        };
        let (Some(x), Some(y)) = (x, y) else {
            return Err(HostError::new("x and y must be finite numbers.", 400));
        };
        if !x.is_finite() || !y.is_finite() {
            return Err(HostError::new("x and y must be finite numbers.", 400));
        }
        let (x, y, display) = self.window_point(window, x, y, display)?;
        let probed = (self.system.probe)(x, y, display);
        if probed.kind == "folder" {
            if let Some(path) = &probed.path {
                self.transfer.note_probe_folder(path);
            }
        }
        polter_json::parse_object(probed.to_json().as_bytes())
            .ok_or_else(|| HostError::new("Invalid drop target.", 500))
    }

    fn display_or_main(&self, display: Option<String>) -> HostResult<u32> {
        let resolved = match display {
            Some(id) => self.resolve_display(id)?,
            None => None,
        };
        Ok(resolved.unwrap_or_else(|| (self.system.main_display_id)()))
    }

    fn clipboard(&self, req: &ApiCall) -> HostResult<Object> {
        let payload = decode(&req.body)?;
        let html = payload.str("html").map(str::to_string);
        let text = payload.str("text").map(str::to_string);
        if html.is_some() || text.is_some() {
            self.run_main(move |s| {
                s.clipboard
                    .set_clipboard_content(text.as_deref(), html.as_deref())
            })??;
            return Ok(Object::new());
        }
        let Some(files) = payload.string_array("files") else {
            return Err(HostError::new(
                "The clipboard payload needs text, html or files.",
                400,
            ));
        };
        let point = match (payload.double("x"), payload.double("y")) {
            (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some((x, y)),
            _ => None,
        };
        let paste = payload.bool("paste") == Some(true);
        let (Some((x, y)), true) = (point, paste) else {
            self.run_main(move |s| s.clipboard.set_clipboard_files(&files))??;
            return Ok(Object::new());
        };
        let (x, y, screen) = self.window_point(
            read_window_id(payload.get("windowId")),
            x,
            y,
            payload.str("display").map(str::to_string),
        )?;
        let resolved: Vec<PastedFile> = self.transfer.pasted_files(&files)?;
        let paths: Vec<PathBuf> = resolved.iter().map(|r| r.path.clone()).collect();
        let main = self.main.clone();
        let paste_into = self.system.paste_into.clone();
        let mut fallback = move || {
            let items = resolved.clone();
            let _ = on_main(&*main, move |s| s.clipboard.write_clipboard_files(&items));
            paste_into(x, y, screen)
        };
        let result = (self.system.drop_files)(&paths, x, y, screen, &mut fallback);
        if result.pending {
            return Ok(polter_json::object! {
                "pasted" => false,
                "dropped" => false,
                "pending" => true,
            });
        }
        Ok(polter_json::object! { "pasted" => result.pasted, "dropped" => result.dropped })
    }

    fn display_mode(&self, req: &ApiCall) -> HostResult<Object> {
        let segments = parts(&req.path);
        let unavailable = || HostError::new("That display is not available.", 404);
        if segments.len() != 4 {
            return Err(unavailable());
        }
        let Some(id) = self.resolve_display(segments[2].to_string())? else {
            return Err(unavailable());
        };
        let mode = decode(&req.body)?;
        if mode.opt_bool("restore")? == Some(true) {
            self.run_main(move |s| s.displays.borrow_mut().revert_mode(id))??;
        } else {
            let width = mode.opt_int("width")?;
            let height = match width {
                Some(_) => mode.opt_int("height")?,
                None => None,
            };
            let hidpi = match height {
                Some(_) => mode.opt_bool("hiDPI")?,
                None => None,
            };
            let (Some(width), Some(height), Some(hidpi)) = (width, height, hidpi) else {
                return Err(HostError::new(
                    "Send width, height and hiDPI, or ask for a restore.",
                    400,
                ));
            };
            self.run_main(move |s| s.displays.borrow_mut().match_mode(id, width, height, hidpi))??;
        }
        self.media.reread_display(id);
        let row = self.run_main(move |s| s.displays.borrow().row(id))?;
        row.map(|r| display_row_json(&r)).ok_or_else(unavailable)
    }

    fn wakeable_report(
        &self,
        my_lans: &[LanSegment],
        access: Option<&TailnetAccess>,
    ) -> Vec<Value> {
        if my_lans.is_empty() {
            return Vec::new();
        }
        let cached = wol::read_wake_cache(&self.system.settings_path);
        if cached.is_empty() {
            return Vec::new();
        }
        let peers: HashMap<&str, &polter_net::Node> = access
            .map(|a| a.peers.iter().map(|n| (n.id.as_str(), n)).collect())
            .unwrap_or_default();
        let items: Vec<Object> = cached
            .values()
            .filter_map(|entry| {
                let node = peers.get(entry.id.as_str());
                if node.is_some_and(|n| n.online) {
                    return None;
                }
                let matched = entry
                    .lan
                    .iter()
                    .find(|l| wol::in_subnet(my_lans, Some(&l.subnet), Some(&l.ip)))?;
                let mut item = polter_json::object! {
                    "id" => entry.id.as_str(),
                    "name" => entry.name.as_str(),
                    "mac" => matched.mac.as_str(),
                    "broadcast" => matched.broadcast.as_str(),
                    "subnet" => matched.subnet.as_str(),
                };
                if let Some(dt) = entry.device_kind.as_deref().filter(|d| !d.is_empty()) {
                    item.insert("deviceType", dt);
                }
                if let Some(raw) = node.and_then(|n| n.seen_at.as_deref()) {
                    if desktops::epoch_seconds(Some(raw)).is_some() {
                        item.insert("lastSeen", raw);
                    }
                }
                Some(item)
            })
            .collect();
        polter_net::stable_sorted(&items, |a, b| {
            polter_json::compare_keys(a.str("name").unwrap_or(""), b.str("name").unwrap_or(""))
                == std::cmp::Ordering::Less
        })
        .into_iter()
        .map(Value::Object)
        .collect()
    }
}

/// The endpoints with a fixed path: method, path and handler.
const ENDPOINTS: [(&str, &str, Endpoint); 19] = [
    ("GET", "/api/device", Host::describe_device),
    ("GET", "/api/control-state", Host::viewing_state),
    ("POST", "/api/control-state", Host::stop_viewing),
    ("GET", "/api/status", Host::status),
    ("POST", "/api/wake", Host::wake),
    ("POST", "/api/update/check", Host::check_update),
    ("POST", "/api/update/install", Host::install_update),
    ("POST", "/api/direct", Host::configure_gate),
    ("POST", "/api/offer", Host::answer_offer),
    ("GET", "/api/drop-target", Host::drop_target),
    ("POST", "/api/drop-target", Host::drop_target),
    ("GET", "/api/clipboard", Host::read_clipboard),
    ("POST", "/api/clipboard", Host::clipboard),
    ("POST", "/api/displays", Host::add_display),
    ("GET", "/api/windows", Host::list_windows),
    ("POST", "/api/windows/pick", Host::pick_window),
    ("GET", "/api/peers", Host::list_peers),
    ("GET", "/api/autostart", Host::autostart),
    ("POST", "/api/autostart", Host::autostart),
];

impl Host {
    /// The tailnet's other computers as Tailscale last reported them, for the hub page of
    /// this computer: name, system, whether online, and the link of each.
    fn list_peers(&self, req: &ApiCall) -> HostResult<Object> {
        local_only(req)?;
        let peers: Vec<Value> = self
            .access()
            .map(|access| access.peers)
            .unwrap_or_default()
            .iter()
            .filter_map(|node| {
                let url = node.url()?;
                let name = node.node_fqdn.trim_matches('.').split('.').next()?;
                Some(Value::Object(polter_json::object! {
                    "name" => name,
                    "os" => node.os.as_str(),
                    "online" => node.online,
                    "url" => url,
                }))
            })
            .collect();
        Ok(polter_json::object! { "peers" => Value::Array(peers) })
    }
}

impl Host {
    /// Start at login for the hub page of this computer: `GET` reads it, `POST {"enabled":
    /// bool}` turns it on or off. Both answer `{"enabled", "available"}` and, when it cannot be
    /// changed, `reason`.
    fn autostart(&self, req: &ApiCall) -> HostResult<Object> {
        local_only(req)?;
        let Some(switch) = self.system.login_switch.clone() else {
            return Err(HostError::new("Start at login is set in the app.", 404));
        };
        if req.method == "POST" {
            let enabled = decode(&req.body)?
                .opt_bool("enabled")?
                .ok_or_else(|| HostError::new("Send enabled: true or false.", 400))?;
            if let Some(why) = (switch.problem)() {
                return Err(HostError::new(why, 409));
            }
            (switch.set)(enabled).map_err(|e| HostError::new(e, 500))?;
        }
        let mut state = polter_json::object! {
            "enabled" => (self.system.starts_at_login)(),
        };
        match (switch.problem)() {
            Some(why) => {
                state.insert("available", false);
                state.insert("reason", why);
            }
            None => {
                state.insert("available", true);
            }
        }
        Ok(state)
    }
}

/// The SVG QR code of `GET /api/qr?text=...`, for this computer only.
fn qr_image(req: &ApiCall) -> HostResult<String> {
    local_only(req)?;
    let text = req.query.get("text").map(String::as_str).unwrap_or("");
    crate::web::qr_svg(text).ok_or_else(|| {
        HostError::new(
            format!("Send text of 1 to {} bytes.", crate::web::QR_TEXT_LIMIT),
            400,
        )
    })
}

/// Handles one API call.
type Endpoint = fn(&Host, &ApiCall) -> HostResult<Object>;

const SESSIONS_PREFIX: &str = "/api/sessions/";
const DISPLAYS_PREFIX: &str = "/api/displays/";

/// `platform` of `/api/status`.
#[cfg(target_os = "macos")]
const PLATFORM: &str = "macos";
#[cfg(target_os = "linux")]
const PLATFORM: &str = "linux";
#[cfg(target_os = "windows")]
const PLATFORM: &str = "windows";

/// The id in `GET /api/windows/<id>/thumbnail`.
fn thumbnail_window(req: &ApiCall) -> Option<&str> {
    if req.method != "GET" {
        return None;
    }
    req.path
        .strip_prefix("/api/windows/")?
        .strip_suffix("/thumbnail")
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

/// The answer about a shared window that is not open (any more).
fn window_gone() -> HostError {
    HostError::new("That window is no longer open.", 404)
}

/// A window that went away while the engine switched to it is a 404 like an unknown one.
fn window_error(error: MediaError) -> HostError {
    match error {
        MediaError::WindowNotFound => window_gone(),
        other => HostError::from(other),
    }
}

/// Refuses a call that did not come from this computer over loopback.
fn local_only(req: &ApiCall) -> HostResult<()> {
    if req.local {
        Ok(())
    } else if cfg!(target_os = "macos") {
        Err(HostError::new("Only this Mac can do that.", 403))
    } else {
        Err(HostError::new("Only this computer can do that.", 403))
    }
}

/// Rejects a frame rate the encoder does not offer; no rate is fine.
fn require_frame_rate(fps: Option<i64>) -> HostResult<()> {
    match fps {
        Some(fps) if !FRAME_RATE_CHOICES.contains(&fps) => {
            Err(HostError::new("That frame rate is not supported.", 400))
        }
        _ => Ok(()),
    }
}

/// The largest capture size the viewer can show, from `maxWidth` and `maxHeight` in device
/// pixels: both positive, each at least 320. Missing or not positive: no limit.
fn read_size_limit(o: &Object) -> HostResult<Option<(i64, i64)>> {
    Ok(match (o.opt_int("maxWidth")?, o.opt_int("maxHeight")?) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w.max(320), h.max(320))),
        _ => None,
    })
}

/// The colour format the viewer asks for, from `colour` (`standard`, `full`, `10bit` or `444`).
fn read_colour(o: &Object) -> Option<ColourFormat> {
    o.get("colour")
        .and_then(Value::as_str)
        .and_then(ColourFormat::from_name)
}

/// What the viewer wants to matter most in the picture, from `priority` (`text` or `motion`).
/// Missing or anything else: unchanged.
fn read_priority(o: &Object) -> Option<ContentPriority> {
    o.get("priority")
        .and_then(Value::as_str)
        .and_then(ContentPriority::from_name)
}

/// Parses a floating-point number: a decimal or `nan` / `inf` / `infinity` with an optional sign; no spaces.
pub fn parse_double(raw: &str) -> Option<f64> {
    if raw.is_empty() || raw.trim() != raw {
        return None;
    }
    raw.parse::<f64>().ok()
}

/// Addresses read once from `POLTER_RTC_ADVERTISE` that direct sessions advertise in place of
/// the detected one, for a host behind NAT or a published container port.
fn advertise_override() -> Option<&'static [String]> {
    static IPS: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    IPS.get_or_init(|| {
        let text = std::env::var("POLTER_RTC_ADVERTISE").ok()?;
        let ips = parse_advertise(&text);
        if ips.is_none() {
            eprintln!("polter: ignoring POLTER_RTC_ADVERTISE={text:?}: expected IP addresses");
        }
        ips
    })
    .as_deref()
}

/// Comma-separated IP literals; `None` when any is not one or none is given.
fn parse_advertise(text: &str) -> Option<Vec<String>> {
    let ips: Vec<String> = text
        .split(',')
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .map(|ip| ip.parse::<std::net::IpAddr>().ok().map(|ip| ip.to_string()))
        .collect::<Option<_>>()?;
    (!ips.is_empty()).then_some(ips)
}

fn lan_json(lans: &[LanSegment]) -> Value {
    Value::Array(lans.iter().map(|l| Value::Object(l.to_object())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advertised_addresses_are_ip_literals() {
        assert_eq!(
            parse_advertise("203.0.113.7"),
            Some(vec!["203.0.113.7".to_string()])
        );
        assert_eq!(
            parse_advertise(" 192.168.1.20 , fd00::1,"),
            Some(vec!["192.168.1.20".to_string(), "fd00::1".to_string()])
        );
        assert_eq!(parse_advertise(""), None);
        assert_eq!(parse_advertise(" , "), None);
        assert_eq!(parse_advertise("192.168.1.20,host.local"), None);
        assert_eq!(parse_advertise("192.168.1.300"), None);
    }

    #[test]
    fn frame_rates_outside_the_choices_are_refused() {
        assert!(require_frame_rate(None).is_ok());
        for fps in FRAME_RATE_CHOICES {
            assert!(require_frame_rate(Some(fps)).is_ok());
        }
        for fps in [0, 24, 59, 240] {
            assert!(require_frame_rate(Some(fps)).is_err());
        }
    }

    #[test]
    fn the_size_limit_needs_both_sides_and_is_at_least_320() {
        let read = |body: &str| read_size_limit(&decode(body.as_bytes()).unwrap());
        assert_eq!(
            read(r#"{"maxWidth":2560,"maxHeight":1440}"#).unwrap(),
            Some((2560, 1440))
        );
        assert_eq!(
            read(r#"{"maxWidth":200,"maxHeight":1000}"#).unwrap(),
            Some((320, 1000))
        );
        assert_eq!(read(r#"{"maxWidth":1280}"#).unwrap(), None);
        assert_eq!(read(r#"{"maxWidth":0,"maxHeight":720}"#).unwrap(), None);
        assert_eq!(read(r#"{"maxWidth":-4,"maxHeight":-4}"#).unwrap(), None);
        assert_eq!(read(r#"{"fps":60}"#).unwrap(), None);
        assert!(read(r#"{"maxWidth":"wide","maxHeight":720}"#).is_err());
    }

    #[test]
    fn the_colour_is_a_known_format_name_and_anything_else_is_ignored() {
        let read = |body: &str| read_colour(&decode(body.as_bytes()).unwrap());
        assert_eq!(read(r#"{"colour":"10bit"}"#), Some(ColourFormat::TenBit));
        assert_eq!(read(r#"{"colour":"444"}"#), Some(ColourFormat::Chroma444));
        assert_eq!(read(r#"{"colour":"full"}"#), Some(ColourFormat::FullRange));
        assert_eq!(
            read(r#"{"colour":"standard"}"#),
            Some(ColourFormat::Standard)
        );
        assert_eq!(read(r#"{}"#), None);
        assert_eq!(read(r#"{"colour":"HDR"}"#), None);
        assert_eq!(read(r#"{"colour":10}"#), None);
    }

    #[test]
    fn the_priority_is_text_or_motion_and_anything_else_is_ignored() {
        let read = |body: &str| read_priority(&decode(body.as_bytes()).unwrap());
        assert_eq!(read(r#"{"priority":"text"}"#), Some(ContentPriority::Text));
        assert_eq!(
            read(r#"{"priority":"motion"}"#),
            Some(ContentPriority::Motion)
        );
        assert_eq!(read(r#"{"fps":60}"#), None);
        assert_eq!(read(r#"{"priority":null}"#), None);
        assert_eq!(read(r#"{"priority":"Motion"}"#), None);
        assert_eq!(read(r#"{"priority":"speed"}"#), None);
        assert_eq!(read(r#"{"priority":1}"#), None);
        assert_eq!(read(r#"{"priority":true}"#), None);
    }
}
