//! Listener: accepts TCP connections and serves each on its own thread.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::connection::{Connection, Handler, Request};
use crate::pacer::TransferPacer;
use crate::response::Response;

/// Idle time allowed for one socket read or write before the connection is dropped.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);

/// Connections from other machines one listener serves at a time; further ones are closed as
/// they arrive. Each holds a thread and two descriptors, so without a bound a peer that opens
/// sockets and sends nothing could use up the process's descriptors. Loopback connections are
/// not counted: they come from this machine, or from a local proxy forwarding its clients.
pub const MAX_REMOTE_CONNECTIONS: usize = 64;

/// Connections one remote address may hold at a time.
pub const MAX_CONNECTIONS_PER_PEER: usize = 24;

/// Why a server did not start or stopped running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerError {
    /// Binding or listening failed.
    Io {
        /// Error kind of the failed call.
        kind: io::ErrorKind,
        /// Error text of the failed call.
        message: String,
    },
    /// The server was stopped before it was listening.
    Cancelled,
}

impl From<io::Error> for ServerError {
    fn from(e: io::Error) -> Self {
        ServerError::Io {
            kind: e.kind(),
            message: e.to_string(),
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServerError::Io { message, .. } => f.write_str(message),
            ServerError::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for ServerError {}

struct Tracked {
    stream: TcpStream,
    peer: Option<IpAddr>,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct State {
    startup: Option<Result<(), ServerError>>,
    stopping: bool,
    accepting: bool,
    listening_port: Option<u16>,
    local_addr: Option<SocketAddr>,
    connections: HashMap<u64, Tracked>,
    next_id: u64,
}

impl State {
    /// Whether a connection from `peer` is one too many: for that address, or for all the
    /// remote addresses together. Never for loopback.
    fn is_full_for(&self, peer: Option<IpAddr>) -> bool {
        let Some(peer) = peer.filter(|ip| !ip.is_loopback()) else {
            return false;
        };
        let (mut remote, mut same) = (0, 0);
        for held in self.connections.values().filter_map(|tracked| tracked.peer) {
            remote += usize::from(!held.is_loopback());
            same += usize::from(held == peer);
        }
        remote >= MAX_REMOTE_CONNECTIONS || same >= MAX_CONNECTIONS_PER_PEER
    }
}

struct Shared {
    host: String,
    port: u16,
    reuse: bool,
    timeout: Duration,
    pacer: Arc<TransferPacer>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        match self.changed.wait(guard) {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn report_bound(&self, state: &mut State, result: Result<(), ServerError>) {
        if state.startup.is_none() {
            state.startup = Some(result);
            self.changed.notify_all();
        }
    }
}

/// HTTP/1.1 server bound to one host and port. Clones share the same server.
#[derive(Clone)]
pub struct Server {
    shared: Arc<Shared>,
}

impl Server {
    /// Server for `host:port` (port 0 picks a free one) with the default timeout.
    pub fn new(host: &str, port: u16, reuse: bool, pacer: Arc<TransferPacer>) -> Server {
        Self::with_timeout(host, port, reuse, DEFAULT_TIMEOUT, pacer)
    }

    /// Server with an explicit I/O timeout; zero disables it.
    pub fn with_timeout(
        host: &str,
        port: u16,
        reuse: bool,
        timeout: Duration,
        pacer: Arc<TransferPacer>,
    ) -> Server {
        Server {
            shared: Arc::new(Shared {
                host: host.to_string(),
                port,
                reuse,
                timeout,
                pacer,
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
            }),
        }
    }

    /// Whether the listener was asked to allow local address reuse.
    pub fn reuse(&self) -> bool {
        self.shared.reuse
    }

    /// Blocks until the listener is up, or returns why it never came up.
    pub fn wait_until_listening(&self) -> Result<(), ServerError> {
        let mut state = self.shared.lock();
        loop {
            if let Some(result) = &state.startup {
                return result.clone();
            }
            state = self.shared.wait(state);
        }
    }

    /// Bound port while listening.
    pub fn listening_port(&self) -> Option<u16> {
        self.shared.lock().listening_port
    }

    /// Binds, then accepts and serves connections on the calling thread until [`Server::stop`].
    pub fn run(
        &self,
        handler: impl Fn(&mut Request<'_>) -> Response + Send + Sync + 'static,
    ) -> Result<(), ServerError> {
        let handler: Arc<Handler> = Arc::new(handler);
        let shared = &self.shared;
        let listener = match bind_listener(shared.host.as_str(), shared.port) {
            Ok(listener) => listener,
            Err(e) => {
                let error = ServerError::from(e);
                shared.report_bound(&mut shared.lock(), Err(error.clone()));
                return Err(error);
            }
        };
        {
            let mut state = shared.lock();
            let local = listener.local_addr().ok();
            state.local_addr = local;
            state.listening_port = local.map(|a| a.port());
            state.accepting = true;
            shared.report_bound(&mut state, Ok(()));
        }
        loop {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) => {
                    if shared.lock().stopping {
                        break;
                    }
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                    ) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    continue;
                }
            };
            if !self.accept(stream, &handler) {
                break;
            }
        }
        drop(listener);
        let mut state = shared.lock();
        state.accepting = false;
        state.listening_port = None;
        state.local_addr = None;
        shared.changed.notify_all();
        Ok(())
    }

    /// Starts serving one accepted connection; false once the server is stopping.
    fn accept(&self, stream: TcpStream, handler: &Arc<Handler>) -> bool {
        let shared = &self.shared;
        let mut state = shared.lock();
        if state.stopping {
            drop(stream);
            return false;
        }
        let peer = stream.peer_addr().ok().map(|addr| addr.ip().to_canonical());
        if state.is_full_for(peer) {
            drop(stream);
            return true;
        }
        let Ok(control) = stream.try_clone() else {
            return true;
        };
        let id = state.next_id;
        state.next_id += 1;
        let cancelled = Arc::new(AtomicBool::new(false));
        state.connections.insert(
            id,
            Tracked {
                stream: control,
                peer,
                cancelled: cancelled.clone(),
                thread: None,
            },
        );
        drop(state);
        let worker_shared = shared.clone();
        let worker_handler = handler.clone();
        let spawned = std::thread::Builder::new()
            .name("http-connection".to_string())
            .spawn(move || {
                let mut connection = Connection::new(
                    stream,
                    worker_shared.timeout,
                    worker_shared.pacer.clone(),
                    cancelled,
                );
                connection.serve(&*worker_handler);
                drop(connection);
                worker_shared.lock().connections.remove(&id);
            });
        let mut state = shared.lock();
        match spawned {
            Ok(thread) => {
                if let Some(entry) = state.connections.get_mut(&id) {
                    entry.thread = Some(thread);
                }
            }
            Err(_) => {
                state.connections.remove(&id);
            }
        }
        true
    }

    /// Closes the listener, cancels every connection and waits for their threads to end.
    pub fn stop(&self) {
        let shared = &self.shared;
        let mut state = shared.lock();
        state.stopping = true;
        while state.accepting {
            let wake = state.local_addr.map(|addr| {
                let ip = match addr.ip() {
                    IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
                    IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                    ip => ip,
                };
                SocketAddr::new(ip, addr.port())
            });
            drop(state);
            if let Some(addr) = wake {
                let _ = TcpStream::connect_timeout(&addr, Duration::from_secs(1));
            }
            state = shared.lock();
            if state.accepting {
                let (guard, _) = match shared
                    .changed
                    .wait_timeout(state, Duration::from_millis(100))
                {
                    Ok(pair) => pair,
                    Err(poisoned) => poisoned.into_inner(),
                };
                state = guard;
            }
        }
        let tracked: Vec<Tracked> = state.connections.drain().map(|(_, t)| t).collect();
        drop(state);
        for t in &tracked {
            t.cancelled.store(true, Ordering::Release);
            let _ = t.stream.shutdown(Shutdown::Both);
        }
        for t in tracked {
            if let Some(thread) = t.thread {
                let _ = thread.join();
            }
        }
        let mut state = shared.lock();
        shared.report_bound(&mut state, Err(ServerError::Cancelled));
    }
}

/// Binds the listening socket. On Windows `SO_EXCLUSIVEADDRUSE` keeps another program from
/// binding the same port over it, which a plain bind there allows.
#[cfg(not(target_os = "windows"))]
fn bind_listener(host: &str, port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((host, port))
}

#[cfg(target_os = "windows")]
fn bind_listener(host: &str, port: u16) -> io::Result<TcpListener> {
    use std::net::ToSocketAddrs;
    let mut last = io::Error::new(io::ErrorKind::InvalidInput, "no address to bind");
    for addr in (host, port).to_socket_addrs()? {
        match polter_win_system::net::tcp_listen(addr, 128) {
            Ok(listener) => return Ok(listener),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_holding(peers: &[IpAddr]) -> State {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut state = State::default();
        for (id, peer) in peers.iter().enumerate() {
            state.connections.insert(
                id as u64,
                Tracked {
                    stream: TcpStream::connect(address).unwrap(),
                    peer: Some(*peer),
                    cancelled: Arc::new(AtomicBool::new(false)),
                    thread: None,
                },
            );
        }
        state
    }

    fn remote(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, last))
    }

    #[test]
    fn one_remote_address_holds_a_bounded_number_of_connections() {
        let mut peers = vec![remote(7); MAX_CONNECTIONS_PER_PEER - 1];
        assert!(!state_holding(&peers).is_full_for(Some(remote(7))));
        peers.push(remote(7));
        let state = state_holding(&peers);
        assert!(state.is_full_for(Some(remote(7))));
        assert!(!state.is_full_for(Some(remote(8))));
    }

    #[test]
    fn remote_addresses_together_hold_a_bounded_number_of_connections() {
        let peers: Vec<IpAddr> = (0..MAX_REMOTE_CONNECTIONS as u8).map(remote).collect();
        let state = state_holding(&peers);
        assert!(state.is_full_for(Some(remote(200))));
        assert!(!state.is_full_for(Some(IpAddr::V4(Ipv4Addr::LOCALHOST))));
        assert!(!state.is_full_for(None));
    }

    #[test]
    fn loopback_connections_are_not_counted() {
        let peers = vec![IpAddr::V6(Ipv6Addr::LOCALHOST); MAX_REMOTE_CONNECTIONS + 1];
        let state = state_holding(&peers);
        assert!(!state.is_full_for(Some(IpAddr::V6(Ipv6Addr::LOCALHOST))));
        assert!(!state.is_full_for(Some(remote(7))));
    }
}
