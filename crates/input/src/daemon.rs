//! The privileged helper: a root launch daemon that injects input at the Lock Screen, its
//! registration, its socket server and the validation of connecting peers.

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, OnceLock};

use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType};
use polter_brand::{APP_NAME, CLI_NAME, DAEMON_LABEL};

use crate::json::{self, base64_decode, Value};
use crate::session::PlatformInputSession;
use crate::sys;

/// Most bytes a client may leave buffered without a newline.
pub const MAX_BUFFER_BYTES: usize = 64 * 1024;
/// Size of one socket read.
const READ_CHUNK: usize = 4096;
/// Listen backlog of the helper's socket.
const LISTEN_BACKLOG: i32 = 4;

/// Folder holding the helper's socket.
pub fn socket_directory() -> String {
    format!("/var/run/{CLI_NAME}")
}

/// Path of the helper's socket.
pub fn socket_path() -> String {
    format!("/var/run/{CLI_NAME}/input.sock")
}

/// Name of the launch daemon property list embedded in the app bundle.
pub fn plist_name() -> String {
    format!("{DAEMON_LABEL}.plist")
}

/// Why the helper could not be registered or unregistered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonServiceError {
    /// The service object could not be created.
    Unavailable,
    /// The system refused, with its description.
    Failed(String),
}

impl std::fmt::Display for DaemonServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DaemonServiceError::Unavailable => f.write_str("launch daemon service unavailable"),
            DaemonServiceError::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for DaemonServiceError {}

/// `SMAppServiceStatusEnabled`.
const STATUS_ENABLED: isize = 1;
/// `SMAppServiceStatusRequiresApproval`.
const STATUS_REQUIRES_APPROVAL: isize = 2;

fn sm_app_service_class() -> Option<&'static AnyClass> {
    if !sys::service_management_linked() {
        return None;
    }
    AnyClass::get(c"SMAppService")
}

/// Registration of the helper as an `SMAppService` launch daemon.
pub struct PrivilegedDaemonService;

impl PrivilegedDaemonService {
    fn service() -> Option<Retained<AnyObject>> {
        let class = sm_app_service_class()?;
        let name = CFString::from_str(&plist_name());
        // SAFETY: CFString is toll-free bridged with NSString, so the pointer is a valid object.
        let name_object: &AnyObject =
            unsafe { &*(CFRetained::as_ptr(&name).as_ptr() as *const AnyObject) };
        // SAFETY: `+[SMAppService daemonServiceWithPlistName:]` takes an NSString and returns
        // an autoreleased SMAppService.
        unsafe { msg_send![class, daemonServiceWithPlistName: name_object] }
    }

    fn status() -> Option<isize> {
        autoreleasepool(|_| {
            let service = Self::service()?;
            // SAFETY: `-[SMAppService status]` takes no arguments and returns an NSInteger.
            Some(unsafe { msg_send![&*service, status] })
        })
    }

    /// Whether the helper is registered and allowed to run.
    pub fn is_enabled() -> bool {
        Self::status() == Some(STATUS_ENABLED)
    }

    /// Registers or unregisters the helper; opens Login Items when approval is needed.
    pub fn set_enabled(enabled: bool) -> Result<(), DaemonServiceError> {
        autoreleasepool(|_| {
            let service = Self::service().ok_or(DaemonServiceError::Unavailable)?;
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let ok: Bool = if enabled {
                // SAFETY: the selector takes an `NSError **` out parameter and returns BOOL.
                unsafe { msg_send![&*service, registerAndReturnError: &mut error] }
            } else {
                // SAFETY: the selector takes an `NSError **` out parameter and returns BOOL.
                unsafe { msg_send![&*service, unregisterAndReturnError: &mut error] }
            };
            if !ok.as_bool() {
                return Err(DaemonServiceError::Failed(error_description(error)));
            }
            if enabled {
                // SAFETY: `-[SMAppService status]` takes no arguments and returns an NSInteger.
                let status: isize = unsafe { msg_send![&*service, status] };
                if status == STATUS_REQUIRES_APPROVAL {
                    if let Some(class) = sm_app_service_class() {
                        // SAFETY: class method with no arguments and no result.
                        let _: () = unsafe { msg_send![class, openSystemSettingsLoginItems] };
                    }
                }
            }
            Ok(())
        })
    }
}

fn error_description(error: *mut AnyObject) -> String {
    if error.is_null() {
        return String::new();
    }
    // SAFETY: `error` is the autoreleased NSError the failing call stored, alive in this pool.
    let description: *mut AnyObject = unsafe { msg_send![error, localizedDescription] };
    if description.is_null() {
        return String::new();
    }
    // SAFETY: `description` is an NSString; UTF8String returns a NUL-terminated buffer or null.
    let utf8: *const c_char = unsafe { msg_send![description, UTF8String] };
    if utf8.is_null() {
        return String::new();
    }
    // SAFETY: non-null and NUL-terminated, valid while the string lives in the pool.
    unsafe { CStr::from_ptr(utf8) }
        .to_string_lossy()
        .into_owned()
}

/// Designated requirement of this executable, which peers must satisfy.
struct Requirement(CFRetained<CFType>);

// SAFETY: a SecRequirement is an immutable CoreFoundation object, safe to share across threads.
unsafe impl Send for Requirement {}
// SAFETY: as above; it is only read after creation.
unsafe impl Sync for Requirement {}

fn trusted_peer_requirement() -> Option<&'static CFType> {
    static REQUIREMENT: OnceLock<Option<Requirement>> = OnceLock::new();
    REQUIREMENT
        .get_or_init(|| {
            let mut self_code: *mut CFType = std::ptr::null_mut();
            // SAFETY: valid out pointer; flags 0.
            let status = unsafe { sys::SecCodeCopySelf(0, &mut self_code) };
            // SAFETY: the out reference is owned by us when non-null.
            let self_code = unsafe { sys::adopt(self_code) };
            if status != sys::ERR_SEC_SUCCESS {
                return None;
            }
            let self_code = self_code?;
            let mut static_code: *mut CFType = std::ptr::null_mut();
            // SAFETY: `self_code` is a live SecCode; valid out pointer.
            let status = unsafe { sys::SecCodeCopyStaticCode(&*self_code, 0, &mut static_code) };
            // SAFETY: the out reference is owned by us when non-null.
            let static_code = unsafe { sys::adopt(static_code) };
            if status != sys::ERR_SEC_SUCCESS {
                return None;
            }
            let static_code = static_code?;
            let mut requirement: *mut CFType = std::ptr::null_mut();
            // SAFETY: `static_code` is a live SecStaticCode; valid out pointer.
            let status = unsafe {
                sys::SecCodeCopyDesignatedRequirement(&*static_code, 0, &mut requirement)
            };
            // SAFETY: the out reference is owned by us when non-null.
            let requirement = unsafe { sys::adopt(requirement) };
            if status != sys::ERR_SEC_SUCCESS {
                return None;
            }
            requirement.map(Requirement)
        })
        .as_ref()
        .map(|r| &*r.0)
}

/// Whether the process at the other end of a connection is signed to satisfy this executable's
/// designated requirement.
pub fn is_trusted_peer(fd: i32) -> bool {
    let Some(requirement) = trusted_peer_requirement() else {
        return false;
    };
    let mut token = [0u32; 8];
    let size = std::mem::size_of_val(&token) as u32;
    let mut len = size;
    // SAFETY: `token` is a writable buffer of `len` bytes for the audit token.
    let result = unsafe {
        sys::getsockopt(
            fd,
            sys::SOL_LOCAL,
            sys::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if result != 0 || len != size {
        return false;
    }
    let token_bytes: Vec<u8> = token.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let token_data = CFData::from_bytes(&token_bytes);
    // SAFETY: reading an immutable framework constant.
    let Some(key) = (unsafe { sys::kSecGuestAttributeAudit }) else {
        return false;
    };
    let attributes = CFDictionary::<CFString, CFData>::from_slices(&[key], &[&*token_data]);
    let mut peer: *mut CFType = std::ptr::null_mut();
    // SAFETY: `attributes` is a live dictionary, the host is null (the system), and `peer` is a
    // valid out pointer.
    let status = unsafe {
        sys::SecCodeCopyGuestWithAttributes(
            std::ptr::null(),
            CFRetained::as_ptr(&attributes).as_ptr().cast(),
            0,
            &mut peer,
        )
    };
    // SAFETY: the out reference is owned by us when non-null.
    let peer = unsafe { sys::adopt(peer) };
    if status != sys::ERR_SEC_SUCCESS {
        return false;
    }
    let Some(peer) = peer else {
        return false;
    };
    // SAFETY: `peer` and `requirement` are live Security objects.
    unsafe { sys::SecCodeCheckValidity(&*peer, 0, requirement) == sys::ERR_SEC_SUCCESS }
}

/// Serializes injection across clients, as the helper's main queue did.
static INJECTION: Mutex<()> = Mutex::new(());

fn with_injection_lock<R>(f: impl FnOnce() -> R) -> R {
    let _guard = INJECTION.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

fn log(message: &str) {
    eprintln!("{APP_NAME} daemon: {message}");
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// One request line from the app, decoded.
#[derive(Clone, Debug, PartialEq)]
pub enum DaemonRequest {
    /// Release a session's held input and forget it.
    Release {
        /// Session key.
        session: String,
    },
    /// Inject a payload on a display.
    Input {
        /// Session key (`display-<id>` when the line has none).
        session: String,
        /// Display id.
        display: u32,
        /// The data-channel message to inject.
        payload: Vec<u8>,
    },
}

/// Decodes one request line (without its newline); `None` for lines the helper skips.
pub fn parse_request_line(line: &[u8]) -> Option<DaemonRequest> {
    if line.is_empty() {
        return None;
    }
    let obj = json::parse(line)?;
    if !matches!(obj, Value::Object(_)) {
        return None;
    }
    let session = obj.get("session").and_then(Value::as_str);
    if obj.get("action").and_then(Value::as_str) == Some("release") {
        if let Some(session) = session.filter(|s| !s.is_empty()) {
            return Some(DaemonRequest::Release {
                session: session.to_owned(),
            });
        }
    }
    let raw_display = obj.get("display").filter(|v| v.is_number())?;
    let decoded = obj
        .get("payloadB64")
        .and_then(Value::as_str)
        .and_then(base64_decode);
    let payload = match decoded {
        Some(bytes) => bytes,
        None => {
            let member = obj.member("payload")?;
            match member.value {
                Value::Object(_) | Value::Array(_) => line[member.span.clone()].to_vec(),
                _ => return None,
            }
        }
    };
    let display = raw_display.as_u32_wrapping()?;
    let session = match session {
        Some(s) if !s.is_empty() => s.to_owned(),
        _ => format!("display-{display}"),
    };
    Some(DaemonRequest::Input {
        session,
        display,
        payload,
    })
}

fn handle_client(mut stream: UnixStream) {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    let mut sessions: HashMap<String, PlatformInputSession> = HashMap::new();
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(n) if n > 0 => n,
            _ => break,
        };
        if buffer.len() + n > MAX_BUFFER_BYTES {
            log(&format!(
                "client exceeded max line buffer ({MAX_BUFFER_BYTES} bytes)"
            ));
            break;
        }
        buffer.extend_from_slice(&chunk[..n]);
        while let Some(newline) = buffer.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=newline).take(newline).collect();
            match parse_request_line(&line) {
                Some(DaemonRequest::Release { session }) => with_injection_lock(|| {
                    if let Some(mut released) = sessions.remove(&session) {
                        released.release_held();
                    }
                }),
                Some(DaemonRequest::Input {
                    session,
                    display,
                    payload,
                }) => with_injection_lock(|| {
                    sys::wake_display();
                    sessions
                        .entry(session)
                        .or_insert_with(|| PlatformInputSession::new(display))
                        .handle_direct(&payload);
                }),
                None => {}
            }
        }
    }
    with_injection_lock(|| {
        for session in sessions.values_mut() {
            session.release_held();
        }
        sessions.clear();
    });
}

/// Runs the helper (`polter --daemon`): listens on the socket and serves trusted clients.
pub fn run_daemon() -> ! {
    // SAFETY: ignoring SIGPIPE has no preconditions.
    unsafe { sys::signal(sys::SIGPIPE, sys::SIG_IGN) };
    let dir = socket_directory();
    let _ = std::fs::DirBuilder::new().mode(0o755).create(&dir);
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
    let path = socket_path();
    let _ = std::fs::remove_file(&path);

    // SAFETY: plain socket creation.
    let server_fd = unsafe { sys::socket(sys::AF_UNIX, sys::SOCK_STREAM, 0) };
    if server_fd < 0 {
        log(&format!("socket() failed ({})", errno()));
        std::process::exit(1);
    }
    let mut addr = sys::SockaddrUn {
        sun_len: 0,
        sun_family: sys::AF_UNIX as u8,
        sun_path: [0; 104],
    };
    let max_len = addr.sun_path.len();
    if let Ok(c_path) = CString::new(path.clone()) {
        // SAFETY: copies at most `max_len - 1` bytes into the zeroed path buffer, leaving a NUL.
        unsafe { sys::strncpy(addr.sun_path.as_mut_ptr(), c_path.as_ptr(), max_len - 1) };
    }
    // SAFETY: `addr` is a valid sockaddr_un of the size passed.
    let bound = unsafe {
        sys::bind(
            server_fd,
            (&addr as *const sys::SockaddrUn).cast(),
            std::mem::size_of::<sys::SockaddrUn>() as u32,
        )
    };
    // SAFETY: `server_fd` is a socket we own.
    if bound != 0 || unsafe { sys::listen(server_fd, LISTEN_BACKLOG) } != 0 {
        log(&format!("bind/listen failed ({})", errno()));
        // SAFETY: closing the socket we own.
        unsafe { sys::close(server_fd) };
        std::process::exit(1);
    }
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
    log(&format!("listening on {path}"));

    loop {
        // SAFETY: the peer address is not requested.
        let client_fd =
            unsafe { sys::accept(server_fd, std::ptr::null_mut(), std::ptr::null_mut()) };
        if client_fd < 0 {
            continue;
        }
        // SAFETY: `accept` returned a new descriptor that nothing else owns.
        let stream = unsafe { UnixStream::from_raw_fd(client_fd) };
        if !is_trusted_peer(client_fd) {
            drop(stream);
            continue;
        }
        let _ = std::thread::Builder::new()
            .name(format!("{DAEMON_LABEL}.client"))
            .spawn(move || handle_client(stream));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_brand() {
        assert_eq!(socket_directory(), "/var/run/polter");
        assert_eq!(socket_path(), "/var/run/polter/input.sock");
        assert_eq!(plist_name(), "dev.polter.host.daemon.plist");
        assert!(socket_path().len() < 104);
    }

    #[test]
    fn release_lines() {
        assert_eq!(
            parse_request_line(br#"{"session":"s1","action":"release"}"#),
            Some(DaemonRequest::Release {
                session: "s1".into()
            })
        );
        // An empty session cannot be released; without a display the line is skipped.
        assert_eq!(
            parse_request_line(br#"{"session":"","action":"release"}"#),
            None
        );
    }

    #[test]
    fn input_lines_prefer_base64_and_fall_back_to_json() {
        assert_eq!(
            parse_request_line(
                br#"{"session":"s1","display":1,"payloadB64":"AQID","payload":{"type":"key"}}"#
            ),
            Some(DaemonRequest::Input {
                session: "s1".into(),
                display: 1,
                payload: vec![1, 2, 3],
            })
        );
        assert_eq!(
            parse_request_line(
                br#"{"session":"s1","display":2,"payloadB64":"%%%%","payload": {"type":"key"} }"#
            ),
            Some(DaemonRequest::Input {
                session: "s1".into(),
                display: 2,
                payload: br#"{"type":"key"}"#.to_vec(),
            })
        );
        assert_eq!(
            parse_request_line(br#"{"display":7,"payload":{"a":1}}"#),
            Some(DaemonRequest::Input {
                session: "display-7".into(),
                display: 7,
                payload: br#"{"a":1}"#.to_vec(),
            })
        );
        assert_eq!(
            parse_request_line(br#"{"session":"","display":-1.5,"payloadB64":""}"#),
            Some(DaemonRequest::Input {
                session: "display-4294967295".into(),
                display: u32::MAX,
                payload: vec![],
            })
        );
    }

    #[test]
    fn skipped_lines() {
        assert_eq!(parse_request_line(b""), None);
        assert_eq!(parse_request_line(b"not json"), None);
        assert_eq!(
            parse_request_line(br#"{"session":"s1","payloadB64":"AQID"}"#),
            None
        );
        assert_eq!(
            parse_request_line(br#"{"session":"s1","display":"1","payloadB64":"AQID"}"#),
            None
        );
        assert_eq!(parse_request_line(br#"{"session":"s1","display":1}"#), None);
    }

    #[test]
    fn forward_lines_parse_back() {
        let mut state = crate::PointerSessionState::default();
        let frame = [0x06, 0x00, 0x00, 0x05, b'E', b'n', b't', b'e', b'r'];
        let line = crate::client::build_forward_line_with_bounds(
            "s1",
            3,
            objc2_core_foundation::CGRect::ZERO,
            &frame,
            &mut state,
            1.0,
        )
        .unwrap();
        let body = line.strip_suffix('\n').unwrap();
        assert_eq!(
            parse_request_line(body.as_bytes()),
            Some(DaemonRequest::Input {
                session: "s1".into(),
                display: 3,
                payload: frame.to_vec(),
            })
        );
        let release = crate::client::release_line("s1");
        assert_eq!(
            parse_request_line(release.trim_end().as_bytes()),
            Some(DaemonRequest::Release {
                session: "s1".into()
            })
        );
    }
}

#[cfg(test)]
mod ffi_tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn service_management_class_loads() {
        assert!(sm_app_service_class().is_some());
    }

    #[test]
    fn peer_validation_accepts_this_executable() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert!(trusted_peer_requirement().is_some());
        assert!(is_trusted_peer(a.as_raw_fd()));
    }

    #[test]
    fn peer_validation_rejects_non_sockets() {
        assert!(!is_trusted_peer(-1));
    }
}
