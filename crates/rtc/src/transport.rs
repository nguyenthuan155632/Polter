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
    process_message, same_endpoint, write_binding_request, DatagramKind, PendingCheck,
};

use crate::internal::{lock, Inner, Io, CHECK_SLOTS};
use crate::media::{drain_audio_ring, drain_tx_slab, handle_rtcp_packet, maybe_send_rtcp_sr};
use crate::platform::{
    datagram_truncated, now_micros, now_millis, poll_sock_and_pipe, select_sock_and_pipe,
    selectable, set_thread_qos_user_interactive, EINTR,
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
pub(crate) fn normalize_peer_addr(v4_mapped: bool, addr: &SocketAddr) -> Option<SocketAddr> {
    if v4_mapped {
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

fn adopt_peer(inner: &Inner, io: &mut Io, peer: &SocketAddr) -> bool {
    if inner.tailnet_only.load(Ordering::Acquire) && !is_tailscale_addr(peer) {
        return false;
    }
    let switched = match &io.peer {
        None => true,
        Some(cur) => !same_endpoint(cur, peer),
    };
    io.peer = Some(*peer);
    if switched && !inner.dtls_ready.load(Ordering::Acquire) {
        lock(&inner.counters).round_trip_millis = 0.0;
        io.path_rtt_millis = 0.0;
    }
    true
}

fn stage_peer(inner: &Inner, io: &mut Io, peer: &SocketAddr) -> bool {
    if inner.tailnet_only.load(Ordering::Acquire) && !is_tailscale_addr(peer) {
        return false;
    }
    io.standby_peer = Some(*peer);
    true
}

impl Inner {
    /// Wakes the I/O thread out of its poll.
    pub(crate) fn wake_io_thread(&self) {
        self.wake.wake();
    }

    /// Calls `on_rate_target` unless the session is being destroyed.
    pub(crate) fn fire_target_bitrate(&self, bitrate_bps: u32) {
        if self.stopping() {
            return;
        }
        self.callbacks.on_rate_target(bitrate_bps);
    }

    /// Calls `on_intra_wanted`, at most once per 300 ms.
    pub(crate) fn fire_request_keyframe(&self) {
        if self.stopping() {
            return;
        }
        let now = now_millis();
        let mut prev = self.intra_asked_millis.load(Ordering::Relaxed);
        while prev == 0 || (now >= prev && (now - prev) >= 300) {
            let next = if now == 0 { 1 } else { now };
            match self.intra_asked_millis.compare_exchange_weak(
                prev,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if !self.stopping() {
                        self.callbacks.on_intra_wanted();
                    }
                    return;
                }
                Err(actual) => prev = actual,
            }
        }
    }

    /// Marks the session disconnected and calls `on_link_down` exactly once.
    pub(crate) fn report_gone(&self) {
        self.connected.store(false, Ordering::Release);
        self.dtls_ready.store(false, Ordering::Release);
        self.dtls_broken.store(true, Ordering::Release);
        if self
            .gone_reported
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
            && !self.stopping()
        {
            self.callbacks.on_link_down();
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
        if !self.inner.dtls_ready.load(Ordering::Acquire) {
            return -1;
        }
        let rc = match self.dtls.write_app_data(packet) {
            Ok(n) => n as i32,
            Err(e) => e.code(),
        };
        dtls_udp_send(self.inner, self.dtls, self.remote);
        rc
    }

    fn on_channel_open(&mut self, _stream_id: u16, label: &[u8]) {
        if self.inner.stopping() {
            return;
        }
        let label = String::from_utf8_lossy(label);
        self.inner.callbacks.on_channel_opened(&label);
    }

    fn on_channel_message(&mut self, _stream_id: u16, _ppid: u32, data: &[u8]) {
        if self.inner.stopping() {
            return;
        }
        self.inner.callbacks.on_channel_data(data);
    }
}

fn pump_dtls_records(inner: &Inner, io: &mut Io) {
    let mut record = [0u8; 1600];
    loop {
        match io.dtls.read_app_data(&mut record) {
            Ok(slen) if slen > 0 => {
                if let Some(sctp) = io.sctp.as_mut() {
                    let mut glue = SctpDtlsGlue {
                        inner,
                        dtls: &mut io.dtls,
                        remote: io.peer,
                    };
                    let _ = sctp.feed_packet(&record[..slen], now_millis(), &mut glue);
                }
                continue;
            }
            Ok(_) => {}
            Err(_) => inner.report_gone(),
        }
        break;
    }
}

fn seed_estimator_rtt(inner: &Inner, io: &mut Io, round_trip_millis: f64) {
    if let Some(new_bps) = io.bwe.on_initial_rtt(round_trip_millis) {
        {
            let mut st = lock(&inner.counters);
            st.estimate_bps = io.bwe.allowed_bps;
            st.encoder_bps = io.bwe.allowed_bps;
        }
        inner.fire_target_bitrate(new_bps);
    }
}

fn start_secure_media(inner: &Inner, io: &mut Io, mut keys: polter_dtls::SrtpKeys) {
    let mut sk = SrtpKeys {
        profile: keys.profile,
        near_key: keys.near_key,
        near_key_len: keys.near_key_len,
        far_key: keys.far_key,
        far_key_len: keys.far_key_len,
    };
    let srtp = Srtp::create(&sk);
    zeroize(&mut sk.near_key);
    zeroize(&mut sk.far_key);
    zeroize(&mut keys.near_key);
    zeroize(&mut keys.far_key);
    let srtp = match srtp {
        Ok(s) => s,
        Err(_) => {
            inner.report_gone();
            return;
        }
    };

    if io.consent_millis == 0 {
        io.consent_millis = now_millis();
    }
    *lock(&inner.srtp) = Some(Arc::new(srtp));
    inner.dtls_ready.store(true, Ordering::Release);
    inner.connected.store(true, Ordering::Release);

    if let Some(sctp) = io.sctp.as_mut() {
        let mut glue = SctpDtlsGlue {
            inner,
            dtls: &mut io.dtls,
            remote: io.peer,
        };
        sctp.start(now_millis(), &mut glue);
    }

    let first_rtt = lock(&inner.counters).round_trip_millis;
    seed_estimator_rtt(inner, io, first_rtt);

    if !inner.stopping() {
        inner.callbacks.on_link_up();
    }
}

fn send_check(inner: &Inner, io: &mut Io, dest: &SocketAddr) {
    if inner.tailnet_only.load(Ordering::Acquire) && !is_tailscale_addr(dest) {
        return;
    }
    let mut req = [0u8; 640];
    let mut txn = [0u8; 12];
    if random_bytes(&mut txn).is_err() {
        return;
    }
    if txn.iter().fold(0u8, |acc, &b| acc | b) == 0 {
        txn[0] = 1;
    }

    let request_len = match write_binding_request(
        &io.far_user,
        &inner.near_user,
        &io.far_secret,
        inner.tie_break,
        &txn,
        &mut req,
    ) {
        Ok(n) if n > 0 => n,
        _ => return,
    };

    io.checks[io.check_cursor] = PendingCheck {
        txn,
        target: Some(*dest),
        sent_micros: now_micros(),
    };
    io.check_cursor = (io.check_cursor + 1) % CHECK_SLOTS;
    if io.check_count < CHECK_SLOTS {
        io.check_count += 1;
    }

    let _ = inner.sock.send_to(&req[..request_len], *dest);
}

fn run_checks(inner: &Inner, io: &mut Io) {
    if inner.ice_ready.load(Ordering::Relaxed) {
        if let Some(remote) = io.peer {
            send_check(inner, io, &remote);
            if let Some(pending) = io.standby_peer {
                send_check(inner, io, &pending);
            }
            return;
        }
    }

    for i in 0..io.far_candidates.len() {
        let cand = io.far_candidates[i];
        send_check(inner, io, &cand);
    }
}

fn same_addr(a: &SocketAddr, b: Option<&SocketAddr>) -> bool {
    b.is_some_and(|b| same_endpoint(a, b))
}

fn set_ice_connected_with_consent(inner: &Inner, io: &mut Io) {
    if !inner.ice_ready.load(Ordering::Relaxed) {
        io.consent_millis = now_millis();
        inner.ice_ready.store(true, Ordering::Release);
    }
}

/// Handles one STUN datagram from `from`; returns true when the receive loop must stop.
fn handle_stun_packet(
    inner: &Inner,
    io: &mut Io,
    pkt: &[u8],
    from: &SocketAddr,
    reply: &mut [u8],
) -> bool {
    let out = match process_message(
        pkt,
        Some(from),
        &inner.near_user,
        &inner.near_secret,
        &io.far_user,
        &io.far_secret,
        &io.checks[..io.check_count],
        reply,
    ) {
        Ok(o) => o,
        Err(_) => return false,
    };
    if out.reply_len() > 0 {
        let _ = inner.sock.send_to(&reply[..out.reply_len()], *from);
    }

    let mut answered_sent_micros = 0u64;
    if let Some(i) = out.answered_check() {
        if i < CHECK_SLOTS {
            answered_sent_micros = io.checks[i].sent_micros;
            io.checks[i] = PendingCheck::default();
        }
    }

    if out.failure_code() == 403 {
        if same_addr(from, io.peer.as_ref()) {
            inner.report_gone();
            let _ = drain_tx_slab(inner, io);
            if inner.stopping() {
                return true;
            }
        } else if same_addr(from, io.standby_peer.as_ref()) {
            io.standby_peer = None;
        }
    } else if out.is_request() {
        let nominated = out.nominated();
        if io.peer.is_none() {
            if adopt_peer(inner, io, from) {
                io.peer_nominated = nominated;
                io.standby_peer = None;
                set_ice_connected_with_consent(inner, io);
            }
        } else if nominated {
            if same_addr(from, io.peer.as_ref()) {
                io.peer_nominated = true;
                io.standby_peer = None;
                set_ice_connected_with_consent(inner, io);
            } else if !inner.ice_ready.load(Ordering::Relaxed)
                || (!io.peer_nominated && !inner.dtls_ready.load(Ordering::Acquire))
            {
                if adopt_peer(inner, io, from) {
                    io.peer_nominated = true;
                    io.standby_peer = None;
                    io.consent_millis = now_millis();
                    inner.ice_ready.store(true, Ordering::Release);
                }
            } else if stage_peer(inner, io, from) {
                send_check(inner, io, from);
            }
        }
    } else if out.is_success() {
        if io.peer.is_none() {
            if adopt_peer(inner, io, from) {
                io.standby_peer = None;
                io.consent_millis = now_millis();
                inner.ice_ready.store(true, Ordering::Release);
            }
        } else if same_addr(from, io.standby_peer.as_ref()) {
            if adopt_peer(inner, io, from) {
                io.standby_peer = None;
                io.consent_millis = now_millis();
            }
        } else if same_addr(from, io.peer.as_ref()) {
            io.consent_millis = now_millis();
            if !inner.ice_ready.load(Ordering::Relaxed) {
                inner.ice_ready.store(true, Ordering::Release);
            }
        }
        if answered_sent_micros > 0 && same_addr(from, io.peer.as_ref()) {
            let now = now_micros();
            if now >= answered_sent_micros {
                let check_rtt = if now > answered_sent_micros {
                    (now - answered_sent_micros) as f64 / 1000.0
                } else {
                    0.001
                };
                {
                    let mut st = lock(&inner.counters);
                    if st.round_trip_millis <= 0.0 {
                        st.round_trip_millis = check_rtt;
                        io.path_rtt_millis = check_rtt;
                    }
                }
                lock(&inner.video_out).update_playout_delay(check_rtt);
                if inner.connected.load(Ordering::Acquire) {
                    seed_estimator_rtt(inner, io, check_rtt);
                }
            }
        }
    }
    false
}

fn handle_dtls_packet(inner: &Inner, io: &mut Io, pkt: &[u8], from: &SocketAddr) {
    if inner.dtls_broken.load(Ordering::Relaxed)
        || !inner.ice_ready.load(Ordering::Acquire)
        || !same_addr(from, io.peer.as_ref())
    {
        return;
    }
    let drc = io.dtls.feed_packet(pkt, now_millis());
    dtls_udp_send(inner, &mut io.dtls, io.peer);
    match drc {
        Ok(FeedResult::Connected(keys)) => start_secure_media(inner, io, keys),
        Ok(FeedResult::AppData) => pump_dtls_records(inner, io),
        Ok(FeedResult::Pending) => {}
        Err(_) => inner.report_gone(),
    }
}

fn run_io_loop(inner: Arc<Inner>, mut io: Box<Io>) {
    let inner: &Inner = &inner;
    let io: &mut Io = &mut io;
    set_thread_qos_user_interactive();
    drop(lock(&inner.video_out));

    let mut inbox = [0u8; 2048];
    let mut reply = [0u8; 128];

    let mut checked_millis = 0u64;
    let mut dtls_ticked_millis = 0u64;
    let mut reported_millis = 0u64;
    let mut pressure = 0i32;

    while !inner.stopping() {
        let mut readable = false;
        if pressure == 3
            && io.pacer.wait_micros > 0
            && io.pacer.wait_micros < 15000
            && selectable(inner.raw_fd)
            && selectable(inner.wake.rd)
        {
            match select_sock_and_pipe(inner.raw_fd, inner.wake.rd, io.pacer.wait_micros) {
                Err(e) if e != EINTR => break,
                Err(_) => {}
                Ok((sr, sock_r, wake_r)) => {
                    if sr > 0 {
                        if wake_r {
                            inner.wake.drain();
                        }
                        readable = sock_r;
                    }
                }
            }
        } else {
            let poll_millis = match pressure {
                3 => 1,
                2 => 2,
                _ => 15,
            };
            match poll_sock_and_pipe(inner.raw_fd, pressure == 1, inner.wake.rd, poll_millis) {
                Err(e) if e != EINTR => break,
                Err(_) => {}
                Ok((sock_r, wake_r)) => {
                    if wake_r {
                        inner.wake.drain();
                    }
                    readable = sock_r;
                }
            }
        }

        if readable {
            loop {
                if inner.stopping() {
                    break;
                }
                let (n, raw_from) = match inner.sock.recv_from(&mut inbox) {
                    Ok((n, a)) if n > 0 => (n, a),
                    Err(e) if datagram_truncated(&e) => continue,
                    _ => break,
                };

                if inner.tailnet_only.load(Ordering::Acquire) && !is_tailscale_addr(&raw_from) {
                    continue;
                }
                let Some(from) = normalize_peer_addr(inner.v4_mapped, &raw_from) else {
                    continue;
                };

                match DatagramKind::of(&inbox[..n]) {
                    DatagramKind::Stun => {
                        if handle_stun_packet(inner, io, &inbox[..n], &from, &mut reply) {
                            break;
                        }
                    }
                    DatagramKind::Dtls => handle_dtls_packet(inner, io, &inbox[..n], &from),
                    DatagramKind::Rtcp => handle_rtcp_packet(inner, io, &mut inbox[..n]),
                    DatagramKind::Rtp | DatagramKind::Unknown => {}
                }
            }
        }

        if inner.stopping() {
            break;
        }

        let now = now_millis();

        // RFC 7675 section 5.1: 30-second STUN consent freshness, enforced before the TX drain.
        if inner.connected.load(Ordering::Relaxed)
            && io.consent_millis > 0
            && now > io.consent_millis
            && (now - io.consent_millis) > 30000
        {
            inner.report_gone();
            if inner.stopping() {
                break;
            }
        }

        drain_audio_ring(inner, io);

        if io.sctp.is_some() && inner.dtls_ready.load(Ordering::Acquire) {
            match io.dtls.flush_tx() {
                Err(_) => inner.report_gone(),
                Ok(true) if io.dtls.has_pending_rx() => pump_dtls_records(inner, io),
                Ok(_) => {}
            }
            if inner.dtls_ready.load(Ordering::Acquire) {
                if let Some(sctp) = io.sctp.as_mut() {
                    let mut glue = SctpDtlsGlue {
                        inner,
                        dtls: &mut io.dtls,
                        remote: io.peer,
                    };
                    sctp.tick(now, &mut glue);
                }
            }
        }

        pressure = drain_tx_slab(inner, io);

        let check_every = if inner.ice_ready.load(Ordering::Relaxed) && io.standby_peer.is_none() {
            5000
        } else {
            50
        };
        if now.wrapping_sub(checked_millis) >= check_every {
            run_checks(inner, io);
            checked_millis = now;
        }

        if inner.ice_ready.load(Ordering::Relaxed)
            && io.peer.is_some()
            && !inner.dtls_ready.load(Ordering::Relaxed)
            && !inner.dtls_broken.load(Ordering::Relaxed)
            && now.wrapping_sub(dtls_ticked_millis) >= 25
        {
            let drc = io.dtls.tick(now);
            dtls_udp_send(inner, &mut io.dtls, io.peer);
            if drc.is_err() {
                inner.report_gone();
            }
            dtls_ticked_millis = now;
        }

        if inner.stopping() {
            break;
        }

        if (reported_millis == 0 || now.wrapping_sub(reported_millis) >= 500)
            && (maybe_send_rtcp_sr(inner, io) > 0 || reported_millis != 0)
        {
            reported_millis = now;
        }
    }
}

/// Starts the I/O thread with the negotiated state (the send lock is held while it is created).
pub(crate) fn transport_start_io(
    inner: &Arc<Inner>,
    io: Box<Io>,
) -> Result<JoinHandle<()>, RtcError> {
    let _guard = lock(&inner.video_out);
    let thread_inner = Arc::clone(inner);
    std::thread::Builder::new()
        .spawn(move || run_io_loop(thread_inner, io))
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
        let mut limit = inner.far_message_limit.load(Ordering::Acquire);
        if limit == 0 || limit > SCTP_MAX_MSG_SIZE {
            limit = SCTP_MAX_MSG_SIZE;
        }
        if utf8.len() > limit as usize {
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
