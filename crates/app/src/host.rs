//! The host state machine and every `/api/` handler behind the HTTP server.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use polter_http::Response;
use polter_json::{Object, Value};
use polter_media::{
    AnswerRequest, CaptureLimits, EngineConfig, EngineHooks, InputSession, MediaEngine, MediaError,
    MediaTransportBackend, ViewerNode,
};
use polter_net::wake_on_lan::{self, LanInterface, WakeContext, WakeResult};
use polter_net::{direct_network, peer_discovery, ts_access, DirectNetworkConfig, TsAccess};
use polter_transfer::{DropResult, DropTargetResult, PlatformTransfer, ResolvedClipboardFile};

use crate::main_thread::{display_row_json, on_main, MainExecutor};
use crate::server::{json_response, HostRequest};

/// Frame rates a viewer may ask for.
pub const SUPPORTED_FRAME_RATES: [i64; 4] = [30, 60, 90, 120];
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

impl From<polter_platform::PlatformError> for HostError {
    fn from(e: polter_platform::PlatformError) -> Self {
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
                message: "Another device is already controlling this host.".to_string(),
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
    pub device_name: Arc<dyn Fn() -> String + Send + Sync>,
    /// "laptop" or "desktop".
    pub device_type: String,
    /// (Screen Recording, Accessibility) granted.
    pub permissions: Arc<dyn Fn() -> (bool, bool) + Send + Sync>,
    /// Login item enabled.
    pub launch_at_login: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Lock Screen input helper enabled.
    pub lock_screen_access: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Wakes the display.
    pub wake_display: Arc<dyn Fn() + Send + Sync>,
    /// Active LAN interfaces.
    pub lan_interfaces: Arc<dyn Fn() -> Vec<LanInterface> + Send + Sync>,
    /// IPv4 interfaces of the direct listener.
    pub direct_interfaces:
        Arc<dyn Fn() -> Vec<direct_network::DirectNetworkInterface> + Send + Sync>,
    /// Main display id.
    pub main_display_id: Arc<dyn Fn() -> u32 + Send + Sync>,
    /// Probes the drop target under a point.
    pub probe: Arc<dyn Fn(f64, f64, u32) -> DropTargetResult + Send + Sync>,
    /// Pastes at a point.
    pub paste_at: Arc<dyn Fn(f64, f64, u32) -> bool + Send + Sync>,
    /// Native file drop.
    pub perform_drop: DropFn,
}

impl HostSystem {
    /// The live services.
    pub fn live(settings_path: PathBuf) -> HostSystem {
        let probe = Arc::new(polter_transfer::DropTargetProbe::new());
        let paste_probe = probe.clone();
        let drag = Arc::new(polter_transfer::NativeFileDrag::new());
        HostSystem {
            settings_path,
            version: crate::system::app_version(),
            device_name: Arc::new(crate::system::device_name),
            device_type: crate::system::local_device_type().to_string(),
            permissions: Arc::new(|| {
                let s = polter_platform::permissions::status();
                (s.screen, s.control)
            }),
            launch_at_login: Arc::new(crate::system::launch_at_login),
            lock_screen_access: Arc::new(polter_input::PrivilegedDaemonService::is_enabled),
            wake_display: Arc::new(polter_platform::power::wake_display),
            lan_interfaces: Arc::new(wake_on_lan::active_lan_interfaces),
            direct_interfaces: Arc::new(direct_network::interfaces),
            main_display_id: Arc::new(|| objc2_core_graphics::CGMainDisplayID()),
            probe: Arc::new(move |x, y, d| probe.probe(x, y, d)),
            paste_at: Arc::new(move |x, y, d| paste_probe.paste_at(x, y, d)),
            perform_drop: Arc::new(move |files, x, y, d, fallback| {
                let cancel = polter_transfer::CancelToken::new();
                drag.perform_drop_with_fallback(files, x, y, d, &cancel, fallback)
            }),
        }
    }
}

/// Mutable host state.
#[derive(Default)]
struct HostState {
    access: Option<TsAccess>,
    network_error: Option<String>,
    display_error: Option<String>,
    direct_config: DirectNetworkConfig,
    direct_listening: bool,
    direct_error: Option<String>,
}

/// Applies a direct configuration to the listener.
pub type DirectApplier = Arc<dyn Fn(&DirectNetworkConfig) -> Result<(), String> + Send + Sync>;

/// The host: state, media engine and API handlers.
pub struct Host {
    me: Weak<Host>,
    system: HostSystem,
    main: Arc<dyn MainExecutor>,
    transfer: PlatformTransfer,
    media: MediaEngine,
    state: Mutex<HostState>,
    direct_update: Mutex<()>,
    on_direct_config_changed: Mutex<Option<DirectApplier>>,
    restore_generation: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The engine's services from the app.
pub struct AppEngineHooks;

struct InputAdapter(polter_input::PlatformInputSession);

impl InputSession for InputAdapter {
    fn handle(&mut self, data: &[u8]) {
        self.0.handle(data);
    }
    fn release_held(&mut self) {
        self.0.release_held();
    }
    fn set_display(&mut self, display_id: u32) {
        self.0.set_display(display_id);
    }
}

impl EngineHooks for AppEngineHooks {
    fn set_session_active(&self, active: bool) {
        polter_platform::power::set_session_active(active);
    }

    fn check_control_direction(
        &self,
        viewer: &ViewerNode,
        switch_direction: bool,
    ) -> Result<(), MediaError> {
        let Some(node) = viewer
            .data
            .as_ref()
            .and_then(|d| d.downcast_ref::<polter_net::Node>())
        else {
            return Ok(());
        };
        peer_discovery::check_control_direction(node, switch_direction)
            .map_err(|_| MediaError::Message(REVERSE_CONTROL_TEXT.to_string()))
    }

    fn connection_path(&self, viewer_id: &str) -> Option<String> {
        ts_access::connection_path(viewer_id)
    }

    fn make_input_session(&self, display_id: u32) -> Box<dyn InputSession> {
        Box::new(InputAdapter(polter_input::PlatformInputSession::new(
            display_id,
        )))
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
        let direct_config = polter_net::settings::load_direct_network(&system.settings_path);
        let media = MediaEngine::new(
            backend,
            hooks,
            EngineConfig {
                trace_dir: None,
                benchmark_fixed_rate: false,
                activity_reason: format!("{} remote session", polter_brand::APP_NAME),
            },
        );
        let host = Arc::new_cyclic(|me: &Weak<Host>| Host {
            me: me.clone(),
            system,
            main,
            transfer,
            media,
            state: Mutex::new(HostState {
                direct_config,
                ..HostState::default()
            }),
            direct_update: Mutex::new(()),
            on_direct_config_changed: Mutex::new(None),
            restore_generation: AtomicU64::new(0),
        });
        let weak = host.me.clone();
        host.media
            .set_on_all_sessions_closed(Some(Arc::new(move || {
                if let Some(host) = weak.upgrade() {
                    host.schedule_display_restore();
                }
            })));
        let main = host.main.clone();
        host.media
            .set_on_session_count_changed(Some(Arc::new(move |count| {
                main.post(Box::new(move |s| s.clipboard.set_watching(count > 0)));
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
    pub fn media(&self) -> &MediaEngine {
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

    /// The transfer service.
    pub fn transfer(&self) -> &PlatformTransfer {
        &self.transfer
    }

    fn schedule_display_restore(&self) {
        let generation = self.restore_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let weak = self.me.clone();
        std::thread::spawn(move || {
            std::thread::sleep(DISPLAY_RESTORE_DELAY);
            let Some(host) = weak.upgrade() else { return };
            if host.restore_generation.load(Ordering::SeqCst) != generation
                || host.media.session_count() != 0
            {
                return;
            }
            host.main.post(Box::new(|s| {
                s.displays.borrow_mut().restore_physical_modes();
            }));
        });
    }

    // MARK: State

    /// Tailscale access.
    pub fn access(&self) -> Option<TsAccess> {
        lock(&self.state).access.clone()
    }

    /// Replaces Tailscale access.
    pub fn set_access(&self, access: Option<TsAccess>) {
        lock(&self.state).access = access;
    }

    /// Tailscale setup error.
    pub fn network_error(&self) -> Option<String> {
        lock(&self.state).network_error.clone()
    }

    /// Sets the Tailscale setup error.
    pub fn set_network_error(&self, error: Option<String>) {
        lock(&self.state).network_error = error;
    }

    /// Virtual display error.
    pub fn display_error(&self) -> Option<String> {
        lock(&self.state).display_error.clone()
    }

    /// Sets the virtual display error.
    pub fn set_display_error(&self, error: Option<String>) {
        lock(&self.state).display_error = error;
    }

    /// Direct network settings.
    pub fn direct_config(&self) -> DirectNetworkConfig {
        lock(&self.state).direct_config.clone()
    }

    /// Direct network error.
    pub fn direct_error(&self) -> Option<String> {
        lock(&self.state).direct_error.clone()
    }

    /// Sets how a direct configuration reaches the listener.
    pub fn set_on_direct_config_changed(&self, applier: Option<DirectApplier>) {
        *lock(&self.on_direct_config_changed) = applier;
    }

    /// Computer name.
    pub fn device_name(&self) -> String {
        (self.system.device_name)()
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

    // MARK: Direct network

    /// Changes the direct settings (one change at a time): validates the port, rotates the
    /// token when asked or when enabling without one, applies it to the listener, saves it
    /// (reverting the listener when saving fails) and ends direct viewers when access ends.
    pub fn update_direct(
        &self,
        enabled: Option<bool>,
        port: Option<u16>,
        rotate_token: bool,
    ) -> HostResult<DirectNetworkConfig> {
        let _serial = lock(&self.direct_update);
        let current = self.direct_config();
        let mut next = current.clone();
        if let Some(enabled) = enabled {
            next.enabled = enabled;
        }
        let result = (|| {
            if let Some(port) = port {
                if port < 1024 || port == ts_access::LOCAL_PORT || port == ts_access::REMOTE_PORT {
                    return Err(HostError::new(
                        "Direct port must be between 1024 and 65535 (excluding 7443 and 17581).",
                        400,
                    ));
                }
                next.port = port;
            }
            if rotate_token || (next.enabled && next.token.is_empty()) {
                next.token = DirectNetworkConfig::generate_token();
            }
            let applier = lock(&self.on_direct_config_changed).clone();
            if let Some(apply) = &applier {
                apply(&next).map_err(|e| HostError::new(e, 500))?;
            }
            if let Err(e) =
                polter_net::settings::save_direct_network(&next, &self.system.settings_path)
            {
                if let Some(apply) = &applier {
                    let _ = apply(&current);
                }
                return Err(HostError::new(crate::main_thread::io_text(&e), 500));
            }
            if !next.enabled || next.token != current.token {
                self.media.end_direct_viewers();
            }
            Ok(())
        })();
        let mut st = lock(&self.state);
        match result {
            Ok(()) => {
                st.direct_listening = next.enabled;
                st.direct_config = next.clone();
                st.direct_error = None;
                Ok(next)
            }
            Err(e) => {
                st.direct_error = Some(e.message.clone());
                Err(e)
            }
        }
    }

    /// The `direct` object of `/api/status` and `/api/direct`.
    pub fn direct_status_payload(&self, include_token: bool) -> Object {
        let ifaces = (self.system.direct_interfaces)();
        let (config, listening, error) = {
            let st = lock(&self.state);
            (
                st.direct_config.clone(),
                st.direct_listening,
                st.direct_error.clone(),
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
                    "url" => direct_network::base_url(&i.address, config.port),
                };
                if with_token {
                    row.insert(
                        "shareUrl",
                        direct_network::share_url(&i.address, config.port, &config.token),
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
                .map(|i| {
                    Value::from(direct_network::share_url(
                        &i.address,
                        config.port,
                        &config.token,
                    ))
                })
                .collect();
            payload.insert("urls", Value::Array(urls));
        }
        payload
    }

    // MARK: API

    /// Answers one API request.
    pub fn handle(&self, req: HostRequest) -> Response {
        match self.route(&req) {
            Ok(value) => json_response(value, 200, &[]),
            Err(e) => e.response(),
        }
    }

    fn route(&self, req: &HostRequest) -> HostResult<Object> {
        let method = req.method.as_str();
        let path = req.path.as_str();
        match (method, path) {
            ("GET", "/api/device") => {
                let mut o = polter_json::object! {
                    "service" => peer_discovery::SERVICE_ID,
                    "name" => self.device_name(),
                    "deviceType" => self.system.device_type.as_str(),
                    "viewing" => self.media.has_viewer(req.client_ip.as_deref()),
                };
                if !req.direct {
                    o.insert("lan", lan_json(&(self.system.lan_interfaces)()));
                }
                Ok(o)
            }
            ("GET", "/api/control-state") => Ok(polter_json::object! {
                "viewing" => self.media.has_viewer(req.client_ip.as_deref()),
            }),
            ("POST", "/api/control-state") => {
                self.media.end_viewers(req.client_ip.as_deref());
                Ok(polter_json::object! { "viewing" => false })
            }
            ("GET", "/api/status") => self.status(req),
            ("POST", "/api/wake") => self.wake(req),
            ("POST", "/api/update/check") => {
                if !req.local {
                    return Err(HostError::new("Local access required.", 403));
                }
                Ok(polter_json::object! {
                    "ok" => true,
                    "update" => update_payload(&self.system.version),
                })
            }
            ("POST", "/api/update/install") => Err(HostError::new("No update available.", 409)),
            ("POST", "/api/direct") => {
                if !req.local {
                    return Err(HostError::new("Local access required.", 403));
                }
                let body = decode(&req.body)?;
                let enabled = body.opt_bool("enabled")?;
                let rotate = body.opt_bool("rotateToken")? == Some(true);
                let port = match body.opt_int("port")? {
                    Some(p) if (1024..=65535).contains(&p) => Some(p as u16),
                    Some(_) => {
                        return Err(HostError::new(
                            "Direct port must be between 1024 and 65535.",
                            400,
                        ))
                    }
                    None => None,
                };
                self.update_direct(enabled, port, rotate)?;
                Ok(self.direct_status_payload(true))
            }
            ("POST", "/api/offer") => self.offer(req).inspect_err(|e| {
                let text = if e.code.is_some() {
                    REVERSE_CONTROL_TEXT.to_string()
                } else {
                    e.message.clone()
                };
                self.media.set_last_session_error(Some(text));
            }),
            ("POST", p) if p.starts_with("/api/sessions/") => self.session_action(req),
            ("GET", p) if p.starts_with("/api/sessions/") && p.ends_with("/stats") => {
                let segments = parts(p);
                let stats = if segments.len() == 4 {
                    self.media.stats(segments[2])
                } else {
                    None
                };
                stats
                    .map(|s| stats_json(&s))
                    .ok_or_else(|| HostError::new("Session closed.", 404))
            }
            ("DELETE", p) if p.starts_with("/api/sessions/") => {
                self.media.close(&p["/api/sessions/".len()..]);
                Ok(Object::new())
            }
            ("GET", "/api/drop-target") | ("POST", "/api/drop-target") => self.drop_target(req),
            ("GET", "/api/clipboard") => {
                let text = self.run_main(|s| s.clipboard.clipboard_text())?;
                Ok(polter_json::object! { "text" => text })
            }
            ("POST", "/api/clipboard") => self.clipboard(req),
            ("POST", "/api/displays") => {
                let v = decode(&req.body)?;
                let (Some(width), Some(height), Some(hi_dpi)) =
                    (v.int("width"), v.int("height"), v.bool("hiDPI"))
                else {
                    return Err(HostError::new("Supply width, height and hiDPI.", 400));
                };
                self.run_main(move |s| {
                    s.displays.borrow_mut().set_virtual(width, height, hi_dpi)
                })??;
                self.set_display_error(None);
                let row = self.run_main(|s| {
                    let d = s.displays.borrow();
                    d.resolve("virtual").and_then(|id| d.row(id))
                })?;
                row.map(|r| display_row_json(&r))
                    .ok_or_else(|| HostError::new("The virtual display is unavailable.", 500))
            }
            ("POST", p) if p.starts_with("/api/displays/") && p.ends_with("/mode") => {
                self.display_mode(req)
            }
            ("DELETE", p) if p.starts_with("/api/displays/") => {
                let id = p["/api/displays/".len()..].to_string();
                let removed = self.run_main(move |s| {
                    let mut d = s.displays.borrow_mut();
                    if !d.list().iter().any(|r| r.is_virtual && r.id == id) {
                        return Err(HostError::new("Virtual display not found.", 404));
                    }
                    d.remove_virtual().map_err(HostError::from)
                })?;
                removed.map(|()| Object::new())
            }
            _ => Err(HostError::new("Unknown endpoint.", 404)),
        }
    }

    fn status(&self, req: &HostRequest) -> HostResult<Object> {
        let (screen, control) = (self.system.permissions)();
        let local_lans = (self.system.lan_interfaces)();
        let (access, network_error, display_error) = {
            let st = lock(&self.state);
            (
                st.access.clone(),
                st.network_error.clone(),
                st.display_error.clone(),
            )
        };
        let same_device = req.local
            || (!req.direct
                && req.client_ip.as_ref().is_some_and(|ip| {
                    access
                        .as_ref()
                        .is_some_and(|a| a.addresses.iter().any(|x| x == ip))
                }));
        let summaries: Vec<Value> = self
            .media
            .session_summaries()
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
        let mut status = polter_json::object! {
            "name" => self.device_name(),
            "platform" => "macos",
            "url" => access.as_ref().map(|a| a.url.clone()),
            "sameDevice" => same_device,
            "networkError" => network_error,
            "displayError" => display_error,
            "screenRecording" => screen,
            "accessibility" => control,
            "launchAtLogin" => (self.system.launch_at_login)(),
            "connections" => self.media.session_count(),
            "sessions" => Value::Array(summaries),
            "displays" => Value::Array(displays),
            "codecs" => Value::Array(codecs),
            "localSettings" => req.local,
            "update" => update_payload(&self.system.version),
            "direct" => self.direct_status_payload(req.local),
            "lan" => lan_json(&local_lans),
        };
        if !req.direct {
            let wakeable = self.wakeable_peers_payload(&local_lans, access.as_ref());
            if !wakeable.is_empty() {
                status.insert("wakeablePeers", Value::Array(wakeable));
            }
        }
        if let Some(error) = self.media.last_session_error() {
            status.insert("lastSessionError", error);
        }
        Ok(status)
    }

    fn wake(&self, req: &HostRequest) -> HostResult<Object> {
        if req.direct {
            return Err(HostError::new("Tailnet access required.", 403));
        }
        let body = decode(&req.body)?;
        let device_name = self.device_name();
        let peer_query = if req.local {
            body.opt_string("peer")?.filter(|q| !q.is_empty())
        } else {
            None
        };
        let result = if let Some(query) = peer_query {
            let cached = wake_on_lan::find_cached_peer(&query, &self.system.settings_path);
            let targets = wake_on_lan::resolve_interfaces(&query, cached.as_ref());
            if !targets.is_empty() {
                let local_lans = (self.system.lan_interfaces)();
                let has_local_match = targets.iter().any(|i| {
                    wake_on_lan::matches_subnet(&local_lans, Some(&i.subnet), Some(&i.ip))
                });
                let discovered = if has_local_match {
                    Vec::new()
                } else {
                    let nodes = self.access().map(|a| a.peers);
                    peer_discovery::discover(
                        &HashMap::new(),
                        nodes,
                        &self.system.settings_path,
                        None,
                    )
                    .unwrap_or_default()
                };
                let mut ctx = WakeContext::new(&discovered, &device_name);
                ctx.local_lans = Some(&local_lans);
                wake_on_lan::wake_interfaces(&targets, None, &ctx)?
            } else if let Some(mac) = wake_on_lan::normalize_mac(&query) {
                wake_on_lan::send_magic_packet(&mac, None, None)?;
                WakeResult {
                    mac,
                    via: device_name,
                    relayed: false,
                }
            } else {
                return Err(HostError::new(
                    format!("No cached MAC address found for '{query}'."),
                    404,
                ));
            }
        } else {
            let Some(mac) = body.str("mac").and_then(wake_on_lan::normalize_mac) else {
                return Err(HostError::new(
                    "Invalid MAC address. Expected XX:XX:XX:XX:XX:XX.",
                    400,
                ));
            };
            let broadcast = body.opt_string("broadcast")?;
            wake_on_lan::send_magic_packet(&mac, broadcast.as_deref(), None)?;
            WakeResult {
                mac,
                via: device_name,
                relayed: false,
            }
        };
        Ok(polter_json::object! {
            "ok" => true,
            "mac" => result.mac,
            "via" => result.via,
            "relayed" => result.relayed,
        })
    }

    fn offer(&self, req: &HostRequest) -> HostResult<Object> {
        (self.system.wake_display)();
        let o = decode(&req.body)?;
        let (Some(sdp), Some(display_id), Some(fps), Some(audio)) = (
            o.str("sdp").map(str::to_string),
            o.str("displayID").map(str::to_string),
            o.int("fps"),
            o.bool("audio"),
        ) else {
            return Err(HostError::new("Invalid offer payload.", 400));
        };
        let Some(display) = self.resolve_display(display_id)? else {
            return Err(HostError::new("This display is unavailable.", 404));
        };
        if !SUPPORTED_FRAME_RATES.contains(&fps) {
            return Err(HostError::new("Unsupported frame rate.", 400));
        }
        let max_bitrate_mbps = o.opt_int("maxBitrateMbps")?;
        let show_cursor = o.opt_bool("showCursor")? == Some(true);
        let codec = o.opt_string("codec")?;
        let preferred_codec = o.opt_string("preferredCodec")?;
        let hevc_level = o
            .opt_int("hevcLevel")?
            .filter(|l| CaptureLimits::hevc_level(*l).is_some());
        let raw_max_width = o.opt_int("maxWidth")?;
        let raw_max_height = o.opt_int("maxHeight")?;
        let max_capture_size = match (raw_max_width, raw_max_height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w.max(320), h.max(320))),
            _ => None,
        };
        let trace = o.opt_bool("trace")? == Some(true);
        let switch_direction = o.opt_bool("switchDirection")? == Some(true) && !req.direct;
        let (host_ips, viewer) = if req.direct {
            let config = self.direct_config();
            if !config.enabled || req.direct_token.as_deref() != Some(config.token.as_str()) {
                return Err(HostError::new("Direct access has expired.", 401));
            }
            let Some(ip) = direct_network::resolve_host_ip(
                req.host_header.as_deref(),
                req.client_ip.as_deref(),
            ) else {
                return Err(HostError::new(
                    "No active IPv4 interface available for Direct Network.",
                    500,
                ));
            };
            (vec![ip], None)
        } else {
            let cached = match self.access() {
                Some(access) => access.cached_link(req.client_ip.as_deref())?,
                None => None,
            };
            let link = match cached {
                Some(link) => link,
                None => ts_access::link(req.client_ip.as_deref())?,
            };
            let node = link.viewer;
            let viewer = ViewerNode {
                id: node.id.clone(),
                tailscale_ips: node.tailscale_ips.clone(),
                data: Some(Arc::new(node)),
            };
            (link.host_ips, Some(viewer))
        };
        let mut request = AnswerRequest::new(sdp, display, fps, host_ips);
        request.max_bitrate_mbps = max_bitrate_mbps;
        request.show_cursor = show_cursor;
        request.codec = codec;
        request.preferred_codec = preferred_codec;
        request.hevc_level = hevc_level;
        request.max_capture_size = max_capture_size;
        request.audio = audio;
        request.viewer = viewer;
        request.direct = req.direct;
        request.switch_direction = switch_direction;
        request.trace = trace;
        let (session_id, answer) = self.media.answer(request)?;
        Ok(polter_json::object! { "sessionID" => session_id, "sdp" => answer })
    }

    fn session_action(&self, req: &HostRequest) -> HostResult<Object> {
        let segments = parts(&req.path);
        if segments.len() != 4 {
            return Err(HostError::new("Unknown endpoint.", 404));
        }
        let session_id = segments[2];
        let action = segments[3];
        let body = decode(&req.body)?;
        if action == "audio" {
            let Some(sdp) = body.str("sdp") else {
                return Err(HostError::new("Invalid audio offer.", 400));
            };
            let Some(answer) = self.media.enable_audio(session_id, sdp)? else {
                return Err(HostError::new("Session closed.", 404));
            };
            return Ok(polter_json::object! { "sdp" => answer });
        }
        if action != "stream" && action != "display" {
            return Err(HostError::new("Unknown endpoint.", 404));
        }
        let target = if action == "display" {
            let requested = body.opt_string("displayId")?;
            let resolved = match requested {
                Some(id) => self.resolve_display(id)?,
                None => None,
            };
            match resolved {
                Some(id) => Some(id),
                None => return Err(HostError::new("Display not found.", 404)),
            }
        } else {
            None
        };
        let max_bitrate_mbps = body.opt_int("maxBitrateMbps")?;
        let update_bitrate = body.opt_bool("updateBitrate")? == Some(true);
        let fps = body.opt_int("fps")?;
        let show_cursor = body.opt_bool("showCursor")?;
        if let Some(fps) = fps {
            if !SUPPORTED_FRAME_RATES.contains(&fps) {
                return Err(HostError::new("Unsupported frame rate.", 400));
            }
        }
        let ok = match target {
            Some(display) => self.media.switch_display(
                session_id,
                display,
                max_bitrate_mbps,
                update_bitrate,
                fps,
                show_cursor,
            )?,
            None => self.media.update_stream(
                session_id,
                max_bitrate_mbps,
                update_bitrate,
                fps,
                show_cursor,
            )?,
        };
        if !ok {
            return Err(HostError::new("Session closed.", 404));
        }
        Ok(Object::new())
    }

    fn drop_target(&self, req: &HostRequest) -> HostResult<Object> {
        let (x, y, display) = if req.method == "POST" {
            let payload = decode(&req.body)?;
            (
                payload.double("x"),
                payload.double("y"),
                payload.str("display").map(str::to_string),
            )
        } else {
            (
                req.query.get("x").and_then(|v| parse_double(v)),
                req.query.get("y").and_then(|v| parse_double(v)),
                req.query.get("display").cloned(),
            )
        };
        let (Some(x), Some(y)) = (x, y) else {
            return Err(HostError::new("Supply finite x and y coordinates.", 400));
        };
        if !x.is_finite() || !y.is_finite() {
            return Err(HostError::new("Supply finite x and y coordinates.", 400));
        }
        let display_id = self.display_or_main(display)?;
        let probed = (self.system.probe)(x, y, display_id);
        if probed.kind == "folder" {
            if let Some(path) = &probed.path {
                self.transfer.register_probed_folder(path);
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

    fn clipboard(&self, req: &HostRequest) -> HostResult<Object> {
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
                "Expected clipboard text, html, or files.",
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
        let resolved: Vec<ResolvedClipboardFile> = self.transfer.resolve_clipboard_files(&files)?;
        let display_id = self.display_or_main(payload.str("display").map(str::to_string))?;
        let paths: Vec<PathBuf> = resolved.iter().map(|r| r.path.clone()).collect();
        let main = self.main.clone();
        let paste_at = self.system.paste_at.clone();
        let mut fallback = move || {
            let items = resolved.clone();
            let _ = on_main(&*main, move |s| s.clipboard.write_clipboard_files(&items));
            paste_at(x, y, display_id)
        };
        let result = (self.system.perform_drop)(&paths, x, y, display_id, &mut fallback);
        if result.pending {
            return Ok(polter_json::object! {
                "pasted" => false,
                "dropped" => false,
                "pending" => true,
            });
        }
        Ok(polter_json::object! { "pasted" => result.pasted, "dropped" => result.dropped })
    }

    fn display_mode(&self, req: &HostRequest) -> HostResult<Object> {
        let segments = parts(&req.path);
        let unavailable = || HostError::new("This display is unavailable.", 404);
        if segments.len() != 4 {
            return Err(unavailable());
        }
        let Some(id) = self.resolve_display(segments[2].to_string())? else {
            return Err(unavailable());
        };
        let mode = decode(&req.body)?;
        if mode.opt_bool("restore")? == Some(true) {
            self.run_main(move |s| s.displays.borrow_mut().restore_mode(id))??;
        } else {
            let width = mode.opt_int("width")?;
            let height = match width {
                Some(_) => mode.opt_int("height")?,
                None => None,
            };
            let hi_dpi = match height {
                Some(_) => mode.opt_bool("hiDPI")?,
                None => None,
            };
            let (Some(width), Some(height), Some(hi_dpi)) = (width, height, hi_dpi) else {
                return Err(HostError::new(
                    "Supply width, height and hiDPI, or request restore.",
                    400,
                ));
            };
            self.run_main(move |s| {
                s.displays
                    .borrow_mut()
                    .match_mode(id, width, height, hi_dpi)
            })??;
        }
        self.media.refresh_display_geometry(id);
        let row = self.run_main(move |s| s.displays.borrow().row(id))?;
        row.map(|r| display_row_json(&r)).ok_or_else(unavailable)
    }

    fn wakeable_peers_payload(
        &self,
        local_lans: &[LanInterface],
        access: Option<&TsAccess>,
    ) -> Vec<Value> {
        if local_lans.is_empty() {
            return Vec::new();
        }
        let cached = wake_on_lan::load_cached_peers(&self.system.settings_path);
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
                let matched = entry.lan.iter().find(|l| {
                    wake_on_lan::matches_subnet(local_lans, Some(&l.subnet), Some(&l.ip))
                })?;
                let mut item = polter_json::object! {
                    "id" => entry.id.as_str(),
                    "name" => entry.name.as_str(),
                    "mac" => matched.mac.as_str(),
                    "broadcast" => matched.broadcast.as_str(),
                    "subnet" => matched.subnet.as_str(),
                };
                if let Some(dt) = entry.device_type.as_deref().filter(|d| !d.is_empty()) {
                    item.insert("deviceType", dt);
                }
                if let Some(raw) = node.and_then(|n| n.last_seen.as_deref()) {
                    if peer_discovery::parse_rfc3339(Some(raw)).is_some() {
                        item.insert("lastSeen", raw);
                    }
                }
                Some(item)
            })
            .collect();
        polter_net::insertion_sorted(&items, |a, b| {
            polter_json::compare_keys(a.str("name").unwrap_or(""), b.str("name").unwrap_or(""))
                == std::cmp::Ordering::Less
        })
        .into_iter()
        .map(Value::Object)
        .collect()
    }
}

/// Parses a floating-point number: a decimal or `nan` / `inf` / `infinity` with an optional sign; no spaces.
pub fn parse_double(raw: &str) -> Option<f64> {
    if raw.is_empty() || raw.trim() != raw {
        return None;
    }
    raw.parse::<f64>().ok()
}

fn lan_json(lans: &[LanInterface]) -> Value {
    Value::Array(lans.iter().map(|l| Value::Object(l.to_object())).collect())
}
