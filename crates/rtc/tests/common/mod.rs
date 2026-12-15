//! Loopback test peer built from the leaf crates, and callback recorders.
#![allow(dead_code)]

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polter_dtls::{Dtls, FeedResult};
use polter_rtc::{Session, SessionCallbacks};
use polter_sctp::SctpCallbacks;
use polter_stun::{demux_packet, PktKind};

/// Milliseconds since the first call (test clock).
pub fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Sleeps `us` microseconds.
pub fn usleep(us: u64) {
    std::thread::sleep(Duration::from_micros(us));
}

/// Non-blocking UDP socket bound to 127.0.0.1 and its port.
pub fn make_loopback_udp_sock() -> (UdpSocket, u16) {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    s.set_nonblocking(true).unwrap();
    let port = s.local_addr().unwrap().port();
    (s, port)
}

/// Non-blocking UDP socket bound to [::1] and its port.
pub fn make_loopback_udp6_sock() -> (UdpSocket, u16) {
    let s = UdpSocket::bind("[::1]:0").unwrap();
    s.set_nonblocking(true).unwrap();
    let port = s.local_addr().unwrap().port();
    (s, port)
}

/// Waits up to `timeout_ms` for a datagram to be readable.
pub fn poll_read(sock: &UdpSocket, timeout_ms: u64) -> bool {
    sock.set_nonblocking(false).unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(timeout_ms)))
        .unwrap();
    let mut b = [0u8; 1];
    let r = sock.peek(&mut b);
    sock.set_nonblocking(true).unwrap();
    r.is_ok()
}

/// Every datagram currently queued on the socket.
pub fn recv_all(sock: &UdpSocket) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rx = [0u8; 2048];
    while let Ok((n, _)) = sock.recv_from(&mut rx) {
        if n == 0 {
            break;
        }
        out.push(rx[..n].to_vec());
    }
    out
}

/// Text of the first line starting with `prefix` (after the prefix).
pub fn parse_answer_field(sdp: &str, prefix: &str) -> Option<String> {
    let p = sdp.find(prefix)? + prefix.len();
    let rest = &sdp[p..];
    let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
    let v = &rest[..end];
    (!v.is_empty()).then(|| v.to_owned())
}

/// First `a=ssrc:` value of the answer.
pub fn parse_answer_ssrc(sdp: &str) -> u32 {
    let p = sdp.find("a=ssrc:").unwrap() + 7;
    let digits: String = sdp[p..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().unwrap()
}

/// Peer SRTP keys from the peer's DTLS keys.
pub fn srtp_keys(k: &polter_dtls::SrtpKeys) -> polter_srtp::SrtpKeys {
    polter_srtp::SrtpKeys {
        profile: k.profile,
        local_key: k.local_key,
        local_key_len: k.local_key_len,
        remote_key: k.remote_key,
        remote_key_len: k.remote_key_len,
    }
}

/// Sends every queued DTLS datagram of `dtls` to `server`.
pub fn flush_dtls(dtls: &mut Dtls, sock: &UdpSocket, server: SocketAddr) {
    while let Some(dg) = dtls.poll_transmit() {
        sock.send_to(&dg, server).unwrap();
    }
}

/// Recorded session callbacks.
#[derive(Default)]
pub struct CbState {
    pub connected_count: AtomicI32,
    pub disconnected_count: AtomicI32,
    pub keyframe_req_count: AtomicI32,
    pub destroy_cb_done: AtomicBool,
    pub destroy_on_disconnect: bool,
    pub rtc_handle: Mutex<Option<Session>>,
    pub dc_open_count: AtomicI32,
    pub dc_label: Mutex<String>,
    pub dc_msg_count: AtomicI32,
    pub dc_msgs: Mutex<Vec<Vec<u8>>>,
    pub bitrates: Mutex<Vec<u32>>,
}

/// Callback sink forwarding into a shared `CbState`.
pub struct Recorder(pub Arc<CbState>);

impl SessionCallbacks for Recorder {
    fn on_connected(&self) {
        self.0.connected_count.fetch_add(1, Ordering::SeqCst);
    }

    fn on_disconnected(&self) {
        self.0.disconnected_count.fetch_add(1, Ordering::SeqCst);
        if self.0.destroy_on_disconnect {
            let rtc = self.0.rtc_handle.lock().unwrap().take();
            drop(rtc);
            self.0.destroy_cb_done.store(true, Ordering::SeqCst);
        }
    }

    fn on_request_keyframe(&self) {
        self.0.keyframe_req_count.fetch_add(1, Ordering::SeqCst);
    }

    fn on_target_bitrate(&self, bitrate_bps: u32) {
        self.0.bitrates.lock().unwrap().push(bitrate_bps);
    }

    fn on_datachannel_open(&self, label: &str) {
        *self.0.dc_label.lock().unwrap() = label.to_owned();
        self.0.dc_open_count.fetch_add(1, Ordering::SeqCst);
    }

    fn on_datachannel_message(&self, data: &[u8]) {
        self.0.dc_msgs.lock().unwrap().push(data.to_vec());
        self.0.dc_msg_count.fetch_add(1, Ordering::SeqCst);
    }
}

/// The peer's SCTP glue: packets go out as DTLS application data to the server.
pub struct PeerSctpCb<'a> {
    pub dtls: &'a mut Dtls,
    pub sock: &'a UdpSocket,
    pub server: SocketAddr,
    pub msgs: &'a mut Vec<Vec<u8>>,
}

impl SctpCallbacks for PeerSctpCb<'_> {
    fn send(&mut self, packet: &[u8]) -> i32 {
        let rc = match self.dtls.write_app_data(packet) {
            Ok(n) => n as i32,
            Err(e) => e.code(),
        };
        flush_dtls(self.dtls, self.sock, self.server);
        rc
    }

    fn on_dc_message(&mut self, _stream_id: u16, _ppid: u32, data: &[u8]) {
        self.msgs.push(data.to_vec());
    }
}

/// Runs ICE (one Binding Request from the peer) and the DTLS handshake (peer as client)
/// against `rtc`; returns the peer's DTLS keys.
#[allow(clippy::too_many_arguments)]
pub fn establish_peer_ice_dtls(
    stats: &dyn Fn() -> polter_rtc::Stats,
    cb: &CbState,
    peer_dtls: &mut Dtls,
    sock: &UdpSocket,
    server: SocketAddr,
    srv_ufrag: &str,
    srv_pwd: &str,
    srv_fp: &str,
    peer_ufrag: &str,
    tiebreaker: u64,
    tx_id: &[u8; 12],
) -> polter_dtls::SrtpKeys {
    peer_dtls.start(false, srv_fp).unwrap();

    let mut stun_req = [0u8; 256];
    let slen = polter_stun::stun_build_binding_request(
        srv_ufrag,
        peer_ufrag,
        srv_pwd,
        tiebreaker,
        tx_id,
        &mut stun_req,
    )
    .unwrap();
    assert!(slen > 20);
    assert_eq!(sock.send_to(&stun_req[..slen], server).unwrap(), slen);

    let mut keys = None;
    let mut dtls_kicked = false;
    let deadline = now_ms() + 5000;
    while now_ms() < deadline && !(keys.is_some() && cb.connected_count.load(Ordering::SeqCst) == 1)
    {
        if stats().ice_connected && !dtls_kicked {
            peer_dtls.tick(now_ms()).unwrap();
            flush_dtls(peer_dtls, sock, server);
            dtls_kicked = true;
        }
        if poll_read(sock, 10) {
            for rx in recv_all(sock) {
                if demux_packet(&rx) == PktKind::Dtls && keys.is_none() {
                    let r = peer_dtls.feed_packet(&rx, now_ms());
                    flush_dtls(peer_dtls, sock, server);
                    if let FeedResult::Connected(k) = r.unwrap() {
                        keys = Some(k);
                    }
                }
            }
        }
        if dtls_kicked && keys.is_none() {
            peer_dtls.tick(now_ms()).unwrap();
            flush_dtls(peer_dtls, sock, server);
        }
    }

    assert_eq!(cb.connected_count.load(Ordering::SeqCst), 1);
    keys.expect("peer DTLS handshake did not complete")
}
