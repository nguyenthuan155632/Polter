//! Sockets and peer addresses, the Tailscale-only filter, ICE connectivity checks, DTLS and
//! SCTP glue, callback dispatch and the I/O thread loop.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;

use polter_dtls::{Dtls, FeedResult};
use polter_sctp::SctpCallbacks;
use polter_srtp::{random_bytes, zeroize, Srtp, SrtpKeys};
use polter_stun::{
    demux_packet, sockaddr_eq, stun_build_binding_request, stun_handle_packet, PktKind, StunTx,
};

use crate::internal::{lock, Inner, Io, STUN_TX_RING};
use crate::media::{drain_audio_ring, drain_tx_slab, handle_rtcp_packet, maybe_send_rtcp_sr};
use crate::platform::{
    now_ms, now_us, poll_sock_and_pipe, select_sock_and_pipe, set_thread_qos_user_interactive,
    EINTR, FD_SETSIZE,
};
use crate::{RtcError, Session, SCTP_MAX_MSG_SIZE};

fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    // Tailscale CGNAT range: 100.64.0.0/10
    (u32::from(ip) & 0xFFC0_0000) == 0x6440_0000
}

/// True for a Tailscale address: IPv4 100.64.0.0/10 (also IPv4-mapped IPv6) or IPv6
/// fd7a:115c:a1e0::/48.
pub fn is_tailscale_addr(addr: &SocketAddr) -> bool {
    match addr {
        SocketAddr::V4(sa) => is_tailscale_ipv4(*sa.ip()),
        SocketAddr::V6(sa6) => {
            if let Some(v4) = sa6.ip().to_ipv4_mapped() {
                return is_tailscale_ipv4(v4);
            }
            let b = sa6.ip().octets();
            b[0] == 0xfd
                && b[1] == 0x7a
                && b[2] == 0x11
                && b[3] == 0x5c
                && b[4] == 0xa1
                && b[5] == 0xe0
        }
    }
}

/// Converts a peer address to the family of the session socket: IPv4-mapped IPv6 on a
/// dual-stack socket, plain IPv4 otherwise (native IPv6 is refused there).
pub(crate) fn normalize_peer_addr(is_dual_stack: bool, addr: &SocketAddr) -> Option<SocketAddr> {
    if is_dual_stack {
        match addr {
            SocketAddr::V4(sa4) => Some(SocketAddr::V6(SocketAddrV6::new(
                sa4.ip().to_ipv6_mapped(),
                sa4.port(),
                0,
                0,
            ))),
            SocketAddr::V6(_) => Some(*addr),
        }
    } else {
        match addr {
            SocketAddr::V4(_) => Some(*addr),
            SocketAddr::V6(sa6) => sa6
                .ip()
                .to_ipv4_mapped()
                .map(|v4| SocketAddr::V4(SocketAddrV4::new(v4, sa6.port()))),
        }
    }
}

/// Socket address of an SDP candidate, parsed with `inet_pton` (IPv4 first, then IPv6).
pub(crate) fn candidate_sockaddr(ip: &[u8], port: u16) -> Option<SocketAddr> {
    if let Some(a4) = crate::platform::inet_pton4(ip) {
        return Some(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(a4), port)));
    }
    if let Some(a6) = crate::platform::inet_pton6(ip) {
        return Some(SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::from(a6),
            port,
            0,
            0,
        )));
    }
    None
}

fn set_active_peer(inner: &Inner, io: &mut Io, peer: &SocketAddr) -> bool {
    if inner.tailscale_only.load(Ordering::Acquire) && !is_tailscale_addr(peer) {
        return false;
    }
    let peer_changed = match &io.remote_addr {
        None => true,
        Some(cur) => !sockaddr_eq(cur, peer),
    };
    io.remote_addr = Some(*peer);
    if peer_changed && !inner.dtls_connected.load(Ordering::Acquire) {
        lock(&inner.stats_lock).rtt_ms = 0.0;
        io.io_rtt_ms = 0.0;
    }
    true
}

fn set_pending_peer(inner: &Inner, io: &mut Io, peer: &SocketAddr) -> bool {
    if inner.tailscale_only.load(Ordering::Acquire) && !is_tailscale_addr(peer) {
        return false;
    }
    io.pending_remote_addr = Some(*peer);
    true
}

impl Inner {
    /// Wakes the I/O thread out of its poll.
    pub(crate) fn wake_io_thread(&self) {
        self.wake.wake();
    }

    /// Calls `on_target_bitrate` unless the session is being destroyed.
    pub(crate) fn fire_target_bitrate(&self, bitrate_bps: u32) {
        if self.stopping() {
            return;
        }
        self.callbacks.on_target_bitrate(bitrate_bps);
    }

    /// Calls `on_request_keyframe`, at most once per 300 ms.
    pub(crate) fn fire_request_keyframe(&self) {
        if self.stopping() {
            return;
        }
        let now = now_ms();
        let mut prev = self.last_kf_req_ms.load(Ordering::Relaxed);
        while prev == 0 || (now >= prev && (now - prev) >= 300) {
            let next = if now == 0 { 1 } else { now };
            match self.last_kf_req_ms.compare_exchange_weak(
                prev,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if !self.stopping() {
                        self.callbacks.on_request_keyframe();
                    }
                    return;
                }
                Err(actual) => prev = actual,
            }
        }
    }

    /// Marks the session disconnected and calls `on_disconnected` exactly once.
    pub(crate) fn notify_disconnected_once(&self) {
        self.connected.store(false, Ordering::Release);
        self.dtls_connected.store(false, Ordering::Release);
        self.dtls_failed.store(true, Ordering::Release);
        if self
            .disconnected_notified
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
            && !self.stopping()
        {
            self.callbacks.on_disconnected();
        }
    }
}

/// Sends every datagram the DTLS endpoint queued to the active peer (dropped without one).
pub(crate) fn dtls_udp_send(inner: &Inner, dtls: &mut Dtls, remote: Option<SocketAddr>) {
    while let Some(dg) = dtls.poll_transmit() {
        if let Some(addr) = remote {
            let _ = inner.sock.send_to(&dg, addr);
        }
    }
}

/// SCTP's view of the session: packets go out as DTLS application data, data-channel
/// events go to the user callbacks.
pub(crate) struct SctpDtlsGlue<'a> {
    pub(crate) inner: &'a Inner,
    pub(crate) dtls: &'a mut Dtls,
    pub(crate) remote: Option<SocketAddr>,
}

impl SctpCallbacks for SctpDtlsGlue<'_> {
    fn send(&mut self, packet: &[u8]) -> i32 {
        if !self.inner.dtls_connected.load(Ordering::Acquire) {
            return -1;
        }
        let rc = match self.dtls.write_app_data(packet) {
            Ok(n) => n as i32,
            Err(e) => e.code(),
        };
        dtls_udp_send(self.inner, self.dtls, self.remote);
        rc
    }

    fn on_dc_open(&mut self, _stream_id: u16, label: &[u8]) {
        if self.inner.stopping() {
            return;
        }
        let label = String::from_utf8_lossy(label);
        self.inner.callbacks.on_datachannel_open(&label);
    }

    fn on_dc_message(&mut self, _stream_id: u16, _ppid: u32, data: &[u8]) {
        if self.inner.stopping() {
            return;
        }
        self.inner.callbacks.on_datachannel_message(data);
    }
}

fn drain_dtls_rx(inner: &Inner, io: &mut Io) {
    let mut sctp_buf = [0u8; 1600];
    loop {
        match io.dtls.read_app_data(&mut sctp_buf) {
            Ok(slen) if slen > 0 => {
                if let Some(sctp) = io.sctp.as_mut() {
                    let mut glue = SctpDtlsGlue {
                        inner,
                        dtls: &mut io.dtls,
                        remote: io.remote_addr,
                    };
                    let _ = sctp.feed_packet(&sctp_buf[..slen], now_ms(), &mut glue);
                }
                continue;
            }
            Ok(_) => {}
            Err(_) => inner.notify_disconnected_once(),
        }
        break;
    }
}

fn maybe_apply_initial_rtt_bwe(inner: &Inner, io: &mut Io, rtt_ms: f64) {
    if let Some(new_bps) = io.bwe.on_initial_rtt(rtt_ms) {
        {
            let mut st = lock(&inner.stats_lock);
            st.available_outgoing_bitrate_bps = io.bwe.target_bps;
            st.target_bitrate_bps = io.bwe.target_bps;
        }
        inner.fire_target_bitrate(new_bps);
    }
}

fn on_dtls_completed(inner: &Inner, io: &mut Io, mut keys: polter_dtls::SrtpKeys) {
    let mut sk = SrtpKeys {
        profile: keys.profile,
        local_key: keys.local_key,
        local_key_len: keys.local_key_len,
        remote_key: keys.remote_key,
        remote_key_len: keys.remote_key_len,
    };
    let srtp = Srtp::create(&sk);
    zeroize(&mut sk.local_key);
    zeroize(&mut sk.remote_key);
    zeroize(&mut keys.local_key);
    zeroize(&mut keys.remote_key);
    let srtp = match srtp {
        Ok(s) => s,
        Err(_) => {
            inner.notify_disconnected_once();
            return;
        }
    };

    if io.last_consent_ms == 0 {
        io.last_consent_ms = now_ms();
    }
    *lock(&inner.srtp) = Some(Arc::new(srtp));
    inner.dtls_connected.store(true, Ordering::Release);
    inner.connected.store(true, Ordering::Release);

    if let Some(sctp) = io.sctp.as_mut() {
        let mut glue = SctpDtlsGlue {
            inner,
            dtls: &mut io.dtls,
            remote: io.remote_addr,
        };
        sctp.start(now_ms(), &mut glue);
    }

    let init_rtt = lock(&inner.stats_lock).rtt_ms;
    maybe_apply_initial_rtt_bwe(inner, io, init_rtt);

    if !inner.stopping() {
        inner.callbacks.on_connected();
    }
}

fn send_stun_check_to(inner: &Inner, io: &mut Io, dest: &SocketAddr) {
    if inner.tailscale_only.load(Ordering::Acquire) && !is_tailscale_addr(dest) {
        return;
    }
    let mut req = [0u8; 640];
    let mut tx_id = [0u8; 12];
    if random_bytes(&mut tx_id).is_err() {
        return;
    }
    if tx_id.iter().fold(0u8, |acc, &b| acc | b) == 0 {
        tx_id[0] = 1;
    }

    let req_len = match stun_build_binding_request(
        &io.remote_ufrag,
        &inner.local_ufrag,
        &io.remote_pwd,
        inner.ice_tie_breaker,
        &tx_id,
        &mut req,
    ) {
        Ok(n) if n > 0 => n,
        _ => return,
    };

    io.stun_txs[io.stun_tx_next] = StunTx {
        id: tx_id,
        dest: Some(*dest),
        sent_us: now_us(),
    };
    io.stun_tx_next = (io.stun_tx_next + 1) % STUN_TX_RING;
    if io.stun_tx_count < STUN_TX_RING {
        io.stun_tx_count += 1;
    }

    let _ = inner.sock.send_to(&req[..req_len], *dest);
}

fn send_outbound_stun_checks(inner: &Inner, io: &mut Io) {
    if inner.ice_connected.load(Ordering::Relaxed) {
        if let Some(remote) = io.remote_addr {
            send_stun_check_to(inner, io, &remote);
            if let Some(pending) = io.pending_remote_addr {
                send_stun_check_to(inner, io, &pending);
            }
            return;
        }
    }

    for i in 0..io.remote_candidates.len() {
        let cand = io.remote_candidates[i];
        send_stun_check_to(inner, io, &cand);
    }
}

fn same_addr(a: &SocketAddr, b: Option<&SocketAddr>) -> bool {
    b.is_some_and(|b| sockaddr_eq(a, b))
}

fn set_ice_connected_with_consent(inner: &Inner, io: &mut Io) {
    if !inner.ice_connected.load(Ordering::Relaxed) {
        io.last_consent_ms = now_ms();
        inner.ice_connected.store(true, Ordering::Release);
    }
}

/// Handles one STUN datagram from `from`; returns true when the receive loop must stop.
fn handle_stun_packet(
    inner: &Inner,
    io: &mut Io,
    pkt: &[u8],
    from: &SocketAddr,
    stun_resp: &mut [u8],
) -> bool {
    let out = match stun_handle_packet(
        pkt,
        Some(from),
        &inner.local_ufrag,
        &inner.local_pwd,
        &io.remote_ufrag,
        &io.remote_pwd,
        &io.stun_txs[..io.stun_tx_count],
        stun_resp,
    ) {
        Ok(o) => o,
        Err(_) => return false,
    };
    if out.resp_len > 0 {
        let _ = inner.sock.send_to(&stun_resp[..out.resp_len], *from);
    }

    let mut matched_sent_us = 0u64;
    if let Some(i) = out.matched_tx_idx {
        if i < STUN_TX_RING {
            matched_sent_us = io.stun_txs[i].sent_us;
            io.stun_txs[i] = StunTx::default();
        }
    }

    if out.error_code == 403 {
        if same_addr(from, io.remote_addr.as_ref()) {
            inner.notify_disconnected_once();
            let _ = drain_tx_slab(inner, io);
            if inner.stopping() {
                return true;
            }
        } else if same_addr(from, io.pending_remote_addr.as_ref()) {
            io.pending_remote_addr = None;
        }
    } else if out.is_binding_request {
        let use_cand = out.use_candidate;
        if io.remote_addr.is_none() {
            if set_active_peer(inner, io, from) {
                io.remote_nominated = use_cand;
                io.pending_remote_addr = None;
                set_ice_connected_with_consent(inner, io);
            }
        } else if use_cand {
            if same_addr(from, io.remote_addr.as_ref()) {
                io.remote_nominated = true;
                io.pending_remote_addr = None;
                set_ice_connected_with_consent(inner, io);
            } else if !inner.ice_connected.load(Ordering::Relaxed)
                || (!io.remote_nominated && !inner.dtls_connected.load(Ordering::Acquire))
            {
                if set_active_peer(inner, io, from) {
                    io.remote_nominated = true;
                    io.pending_remote_addr = None;
                    io.last_consent_ms = now_ms();
                    inner.ice_connected.store(true, Ordering::Release);
                }
            } else if set_pending_peer(inner, io, from) {
                send_stun_check_to(inner, io, from);
            }
        }
    } else if out.is_binding_response {
        if io.remote_addr.is_none() {
            if set_active_peer(inner, io, from) {
                io.pending_remote_addr = None;
                io.last_consent_ms = now_ms();
                inner.ice_connected.store(true, Ordering::Release);
            }
        } else if same_addr(from, io.pending_remote_addr.as_ref()) {
            if set_active_peer(inner, io, from) {
                io.pending_remote_addr = None;
                io.last_consent_ms = now_ms();
            }
        } else if same_addr(from, io.remote_addr.as_ref()) {
            io.last_consent_ms = now_ms();
            if !inner.ice_connected.load(Ordering::Relaxed) {
                inner.ice_connected.store(true, Ordering::Release);
            }
        }
        if matched_sent_us > 0 && same_addr(from, io.remote_addr.as_ref()) {
            let now_us = now_us();
            if now_us >= matched_sent_us {
                let stun_rtt_ms = if now_us > matched_sent_us {
                    (now_us - matched_sent_us) as f64 / 1000.0
                } else {
                    0.001
                };
                {
                    let mut st = lock(&inner.stats_lock);
                    if st.rtt_ms <= 0.0 {
                        st.rtt_ms = stun_rtt_ms;
                        io.io_rtt_ms = stun_rtt_ms;
                    }
                }
                lock(&inner.send_lock).update_playout_delay(stun_rtt_ms);
                if inner.connected.load(Ordering::Acquire) {
                    maybe_apply_initial_rtt_bwe(inner, io, stun_rtt_ms);
                }
            }
        }
    }
    false
}

fn handle_dtls_packet(inner: &Inner, io: &mut Io, pkt: &[u8], from: &SocketAddr) {
    if inner.dtls_failed.load(Ordering::Relaxed)
        || !inner.ice_connected.load(Ordering::Acquire)
        || !same_addr(from, io.remote_addr.as_ref())
    {
        return;
    }
    let drc = io.dtls.feed_packet(pkt, now_ms());
    dtls_udp_send(inner, &mut io.dtls, io.remote_addr);
    match drc {
        Ok(FeedResult::Connected(keys)) => on_dtls_completed(inner, io, keys),
        Ok(FeedResult::AppData) => drain_dtls_rx(inner, io),
        Ok(FeedResult::Pending) => {}
        Err(_) => inner.notify_disconnected_once(),
    }
}

fn io_thread_main(inner: Arc<Inner>, mut io: Box<Io>) {
    let inner: &Inner = &inner;
    let io: &mut Io = &mut io;
    set_thread_qos_user_interactive();
    drop(lock(&inner.send_lock));

    let mut rx_buf = [0u8; 2048];
    let mut stun_resp = [0u8; 128];

    let mut last_stun_ms = 0u64;
    let mut last_dtls_tick_ms = 0u64;
    let mut last_sr_ms = 0u64;
    let mut tx_backpressure = 0i32;

    while !inner.stopping() {
        let mut sock_readable = false;
        if tx_backpressure == 3
            && io.pacer_next_wait_us > 0
            && io.pacer_next_wait_us < 15000
            && inner.sock_fd >= 0
            && inner.sock_fd < FD_SETSIZE
            && inner.wake.rd >= 0
            && inner.wake.rd < FD_SETSIZE
        {
            match select_sock_and_pipe(inner.sock_fd, inner.wake.rd, io.pacer_next_wait_us) {
                Err(e) if e != EINTR => break,
                Err(_) => {}
                Ok((sr, sock_r, wake_r)) => {
                    if sr > 0 {
                        if wake_r {
                            inner.wake.drain();
                        }
                        sock_readable = sock_r;
                    }
                }
            }
        } else {
            let poll_timeout_ms = match tx_backpressure {
                3 => 1,
                2 => 2,
                _ => 15,
            };
            match poll_sock_and_pipe(
                inner.sock_fd,
                tx_backpressure == 1,
                inner.wake.rd,
                poll_timeout_ms,
            ) {
                Err(e) if e != EINTR => break,
                Err(_) => {}
                Ok((sock_r, wake_r)) => {
                    if wake_r {
                        inner.wake.drain();
                    }
                    sock_readable = sock_r;
                }
            }
        }

        if sock_readable {
            loop {
                if inner.stopping() {
                    break;
                }
                let (n, raw_from) = match inner.sock.recv_from(&mut rx_buf) {
                    Ok((n, a)) if n > 0 => (n, a),
                    _ => break,
                };

                if inner.tailscale_only.load(Ordering::Acquire) && !is_tailscale_addr(&raw_from) {
                    continue;
                }
                let Some(from) = normalize_peer_addr(inner.is_dual_stack, &raw_from) else {
                    continue;
                };

                match demux_packet(&rx_buf[..n]) {
                    PktKind::Stun => {
                        if handle_stun_packet(inner, io, &rx_buf[..n], &from, &mut stun_resp) {
                            break;
                        }
                    }
                    PktKind::Dtls => handle_dtls_packet(inner, io, &rx_buf[..n], &from),
                    PktKind::Rtcp => handle_rtcp_packet(inner, io, &mut rx_buf[..n]),
                    PktKind::Rtp | PktKind::Unknown => {}
                }
            }
        }

        if inner.stopping() {
            break;
        }

        let now = now_ms();

        // RFC 7675 section 5.1: 30-second STUN consent freshness, enforced before the TX drain.
        if inner.connected.load(Ordering::Relaxed)
            && io.last_consent_ms > 0
            && now > io.last_consent_ms
            && (now - io.last_consent_ms) > 30000
        {
            inner.notify_disconnected_once();
            if inner.stopping() {
                break;
            }
        }

        drain_audio_ring(inner, io);

        if io.sctp.is_some() && inner.dtls_connected.load(Ordering::Acquire) {
            match io.dtls.flush_tx() {
                Err(_) => inner.notify_disconnected_once(),
                Ok(true) if io.dtls.has_pending_rx() => drain_dtls_rx(inner, io),
                Ok(_) => {}
            }
            if inner.dtls_connected.load(Ordering::Acquire) {
                if let Some(sctp) = io.sctp.as_mut() {
                    let mut glue = SctpDtlsGlue {
                        inner,
                        dtls: &mut io.dtls,
                        remote: io.remote_addr,
                    };
                    sctp.tick(now, &mut glue);
                }
            }
        }

        tx_backpressure = drain_tx_slab(inner, io);

        let stun_interval =
            if inner.ice_connected.load(Ordering::Relaxed) && io.pending_remote_addr.is_none() {
                5000
            } else {
                50
            };
        if now.wrapping_sub(last_stun_ms) >= stun_interval {
            send_outbound_stun_checks(inner, io);
            last_stun_ms = now;
        }

        if inner.ice_connected.load(Ordering::Relaxed)
            && io.remote_addr.is_some()
            && !inner.dtls_connected.load(Ordering::Relaxed)
            && !inner.dtls_failed.load(Ordering::Relaxed)
            && now.wrapping_sub(last_dtls_tick_ms) >= 25
        {
            let drc = io.dtls.tick(now);
            dtls_udp_send(inner, &mut io.dtls, io.remote_addr);
            if drc.is_err() {
                inner.notify_disconnected_once();
            }
            last_dtls_tick_ms = now;
        }

        if inner.stopping() {
            break;
        }

        if (last_sr_ms == 0 || now.wrapping_sub(last_sr_ms) >= 500)
            && (maybe_send_rtcp_sr(inner, io) > 0 || last_sr_ms != 0)
        {
            last_sr_ms = now;
        }
    }
}

/// Starts the I/O thread with the negotiated state (the send lock is held while it is created).
pub(crate) fn transport_start_io(
    inner: &Arc<Inner>,
    io: Box<Io>,
) -> Result<JoinHandle<()>, RtcError> {
    let _guard = lock(&inner.send_lock);
    let thread_inner = Arc::clone(inner);
    std::thread::Builder::new()
        .spawn(move || io_thread_main(thread_inner, io))
        .map_err(|_| RtcError::ThreadSpawn)
}

impl Session {
    /// Queues a UTF-8 data-channel message (up to the peer's `a=max-message-size`, at most
    /// 262,144 bytes) for reliable ordered delivery by the I/O thread. Thread-safe.
    pub fn send_datachannel(&self, utf8: &[u8]) -> Result<(), RtcError> {
        let inner = &self.inner;
        let Some(shared) = lock(&inner.sctp_shared).clone() else {
            return Err(RtcError::InvalidArgument);
        };
        let mut effective_max = inner.peer_max_dc_msg_size.load(Ordering::Acquire);
        if effective_max == 0 || effective_max > SCTP_MAX_MSG_SIZE {
            effective_max = SCTP_MAX_MSG_SIZE;
        }
        if utf8.len() > effective_max as usize {
            return Err(RtcError::MessageTooLarge);
        }
        if !inner.connected.load(Ordering::Acquire) {
            return Err(RtcError::NotConnected);
        }
        shared.enqueue_text(utf8).map_err(RtcError::DataChannel)?;
        inner.wake_io_thread();
        Ok(())
    }
}
