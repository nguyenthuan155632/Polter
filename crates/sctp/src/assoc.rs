//! Association state, framing, handshake, packet input and timers.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::crc32c::sctp_packet_crc32c;
use crate::*;

pub(crate) const SCTP_TX_MASK: u32 = SCTP_TX_WINDOW - 1;
pub(crate) const SCTP_RX_OOO_MASK: u32 = SCTP_RX_OOO_SLOTS - 1;
pub(crate) const RX_OOO_DATA_CAP: usize = 1200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SctpState {
    Closed,
    CookieWait,
    CookieEchoed,
    Established,
}

#[derive(Clone)]
pub(crate) struct TxChunk {
    pub(crate) tsn: u32,
    pub(crate) ppid: u32,
    pub(crate) stream_id: u16,
    pub(crate) stream_seq: u16,
    pub(crate) len: u16,
    pub(crate) flags: u8,
    pub(crate) sent: bool,
    pub(crate) sacked: u8,
    pub(crate) miss_indications: u8,
    pub(crate) send_ms: u64,
    pub(crate) data: [u8; SCTP_MAX_CHUNK_PAYLOAD],
}

impl Default for TxChunk {
    fn default() -> Self {
        TxChunk {
            tsn: 0,
            ppid: 0,
            stream_id: 0,
            stream_seq: 0,
            len: 0,
            flags: 0,
            sent: false,
            sacked: 0,
            miss_indications: 0,
            send_ms: 0,
            data: [0u8; SCTP_MAX_CHUNK_PAYLOAD],
        }
    }
}

#[derive(Clone)]
pub(crate) struct RxOoo {
    pub(crate) valid: bool,
    pub(crate) delivered: bool,
    pub(crate) flags: u8,
    pub(crate) stream_id: u16,
    pub(crate) stream_seq: u16,
    pub(crate) len: u16,
    pub(crate) tsn: u32,
    pub(crate) ppid: u32,
    pub(crate) data: [u8; RX_OOO_DATA_CAP],
}

impl Default for RxOoo {
    fn default() -> Self {
        RxOoo {
            valid: false,
            delivered: false,
            flags: 0,
            stream_id: 0,
            stream_seq: 0,
            len: 0,
            tsn: 0,
            ppid: 0,
            data: [0u8; RX_OOO_DATA_CAP],
        }
    }
}

/// One SCTP association over DTLS with its data-channel state.
pub struct Sctp {
    pub(crate) cfg: SctpConfig,
    pub(crate) state: SctpState,

    pub(crate) local_vtag: u32,
    pub(crate) peer_vtag: u32,
    pub(crate) local_init_tsn: u32,
    pub(crate) next_tsn: u32,
    pub(crate) peer_cum_tsn: u32,
    pub(crate) has_peer_tsn: bool,

    pub(crate) peer_a_rwnd: u32,
    pub(crate) cwnd: u32,
    pub(crate) ssthresh: u32,
    pub(crate) flight_bytes: u32,

    pub(crate) cookie_secret: [u8; 32],
    pub(crate) peer_cookie: [u8; 512],
    pub(crate) peer_cookie_len: usize,

    pub(crate) t1_expire_ms: u64,
    pub(crate) t1_active: bool,
    pub(crate) t3_expire_ms: u64,
    pub(crate) t3_active: bool,
    pub(crate) rto_ms: u64,
    pub(crate) sack_expire_ms: u64,
    pub(crate) sack_pending: bool,
    pub(crate) rx_unacked_pkts: u32,
    pub(crate) dup_tsns: [u32; 8],
    pub(crate) dup_tsn_count: usize,

    pub(crate) out_ssn: [u16; SCTP_MAX_STREAMS as usize],
    pub(crate) in_ssn: [u16; SCTP_MAX_STREAMS as usize],

    pub(crate) shared: Arc<SctpShared>,

    pub(crate) tx_chunks: Vec<TxChunk>,
    pub(crate) tx_tail: u32,
    pub(crate) tx_next_send: u32,
    pub(crate) tx_head: u32,

    pub(crate) rx_ooo: Vec<RxOoo>,
    pub(crate) rx_msg_in_progress: bool,
    pub(crate) rx_msg_stream_id: u16,
    pub(crate) rx_msg_stream_seq: u16,
    pub(crate) rx_msg_ppid: u32,
    pub(crate) rx_msg_len: usize,
    pub(crate) rx_msg_buf: Vec<u8>,
}

/// First 16 bytes of HMAC-SHA256(secret, body); false if the MAC cannot be computed.
fn compute_cookie_mac(secret: &[u8; 32], body: &[u8], out_mac: &mut [u8; 16]) -> bool {
    let mut mac = match <Hmac<Sha256> as KeyInit>::new_from_slice(secret) {
        Ok(m) => m,
        Err(_) => return false,
    };
    mac.update(&body[..32]);
    let mut digest: [u8; 32] = mac.finalize().into_bytes().into();
    out_mac.copy_from_slice(&digest[..16]);
    zeroize(&mut digest);
    true
}

fn zeroize(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *b = 0;
    }
    std::hint::black_box(buf);
}

impl Sctp {
    /// Creates an association, drawing the verification tag, initial TSN and cookie secret
    /// (4, 4 and 32 bytes, in that order) from `fill_random`, which returns false on failure.
    pub fn create(
        cfg: &SctpConfig,
        fill_random: &mut dyn FnMut(&mut [u8]) -> bool,
    ) -> Result<Sctp, SctpError> {
        let mut vtag = [0u8; 4];
        let mut tsn = [0u8; 4];
        let mut secret = [0u8; 32];
        if !fill_random(&mut vtag) || !fill_random(&mut tsn) || !fill_random(&mut secret) {
            zeroize(&mut secret);
            return Err(SctpError::RandomFailed);
        }
        let s = Self::create_with_values(
            cfg,
            u32::from_ne_bytes(vtag),
            u32::from_ne_bytes(tsn),
            secret,
        );
        zeroize(&mut secret);
        Ok(s)
    }

    /// Creates an association with explicit initial values (a zero tag becomes 0x54524301).
    pub fn create_with_values(
        cfg: &SctpConfig,
        local_vtag: u32,
        local_init_tsn: u32,
        cookie_secret: [u8; 32],
    ) -> Sctp {
        let mut cfg = *cfg;
        if cfg.local_port == 0 {
            cfg.local_port = 5000;
        }
        if cfg.remote_port == 0 {
            cfg.remote_port = 5000;
        }
        Sctp {
            cfg,
            state: SctpState::Closed,
            local_vtag: if local_vtag == 0 {
                0x5452_4301
            } else {
                local_vtag
            },
            peer_vtag: 0,
            local_init_tsn,
            next_tsn: local_init_tsn,
            peer_cum_tsn: 0,
            has_peer_tsn: false,
            peer_a_rwnd: SCTP_DEFAULT_RWND,
            cwnd: 65536,
            ssthresh: SCTP_DEFAULT_RWND,
            flight_bytes: 0,
            cookie_secret,
            peer_cookie: [0u8; 512],
            peer_cookie_len: 0,
            t1_expire_ms: 0,
            t1_active: false,
            t3_expire_ms: 0,
            t3_active: false,
            rto_ms: 200,
            sack_expire_ms: 0,
            sack_pending: false,
            rx_unacked_pkts: 0,
            dup_tsns: [0u32; 8],
            dup_tsn_count: 0,
            out_ssn: [0u16; SCTP_MAX_STREAMS as usize],
            in_ssn: [0u16; SCTP_MAX_STREAMS as usize],
            shared: Arc::new(SctpShared::new()),
            tx_chunks: vec![TxChunk::default(); SCTP_TX_WINDOW as usize],
            tx_tail: 0,
            tx_next_send: 0,
            tx_head: 0,
            rx_ooo: vec![RxOoo::default(); SCTP_RX_OOO_SLOTS as usize],
            rx_msg_in_progress: false,
            rx_msg_stream_id: 0,
            rx_msg_stream_seq: 0,
            rx_msg_ppid: 0,
            rx_msg_len: 0,
            rx_msg_buf: vec![0u8; SCTP_MAX_MSG_SIZE],
        }
    }

    /// Handle to the thread-safe part (text queue and state flags) for other threads.
    pub fn shared(&self) -> Arc<SctpShared> {
        Arc::clone(&self.shared)
    }

    /// Frames `chunks` in a common header with `vtag` and CRC-32C and sends it; returns the
    /// sink's result, or -1 if the packet would exceed 1400 bytes.
    pub(crate) fn send_raw_packet(
        &self,
        cb: &mut dyn SctpCallbacks,
        vtag: u32,
        chunks: &[u8],
    ) -> i32 {
        if 12 + chunks.len() > 1400 {
            return -1;
        }
        let mut pkt = [0u8; 1400];
        wr_be16(&mut pkt[0..], self.cfg.local_port);
        wr_be16(&mut pkt[2..], self.cfg.remote_port);
        wr_be32(&mut pkt[4..], vtag);
        wr_le32(&mut pkt[8..], 0);
        pkt[12..12 + chunks.len()].copy_from_slice(chunks);
        let total_len = 12 + chunks.len();
        let crc = sctp_packet_crc32c(&pkt[..total_len]);
        wr_le32(&mut pkt[8..], crc);
        cb.send(&pkt[..total_len])
    }

    fn send_init(&mut self, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        let mut chunk = [0u8; 24];
        chunk[0] = SCTP_CHUNK_INIT;
        chunk[1] = 0;
        wr_be16(&mut chunk[2..], 24);
        wr_be32(&mut chunk[4..], self.local_vtag);
        wr_be32(&mut chunk[8..], SCTP_DEFAULT_RWND);
        wr_be16(&mut chunk[12..], SCTP_MAX_STREAMS);
        wr_be16(&mut chunk[14..], SCTP_MAX_STREAMS);
        wr_be32(&mut chunk[16..], self.local_init_tsn);
        // RFC 3758 3.3.1: Forward-TSN-Supported parameter (type 0xC000, length 4).
        wr_be16(&mut chunk[20..], SCTP_PARAM_FORWARD_TSN_SUPPORTED);
        wr_be16(&mut chunk[22..], 4);

        let _ = self.send_raw_packet(cb, 0, &chunk);
        self.t1_active = true;
        self.t1_expire_ms = now_ms.wrapping_add(self.rto_ms);
    }

    fn send_init_ack(
        &mut self,
        peer_vtag: u32,
        peer_init_tsn: u32,
        peer_rwnd: u32,
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        let mut cookie = [0u8; SCTP_COOKIE_SIZE];
        wr_be32(&mut cookie[0..], SCTP_COOKIE_MAGIC);
        wr_be32(&mut cookie[4..], self.local_vtag);
        wr_be32(&mut cookie[8..], peer_vtag);
        wr_be32(&mut cookie[12..], self.local_init_tsn);
        wr_be32(&mut cookie[16..], peer_init_tsn);
        wr_be32(&mut cookie[20..], peer_rwnd);
        wr_be32(&mut cookie[24..], (now_ms >> 32) as u32);
        wr_be32(&mut cookie[28..], (now_ms & 0xFFFF_FFFF) as u32);
        let mut mac = [0u8; 16];
        if !compute_cookie_mac(&self.cookie_secret, &cookie, &mut mac) {
            return; // fail closed: drop INIT if the MAC fails
        }
        cookie[32..48].copy_from_slice(&mac);

        const LEN: usize = 20 + 4 + SCTP_COOKIE_SIZE + 4;
        let mut chunk = [0u8; LEN];
        chunk[0] = SCTP_CHUNK_INIT_ACK;
        chunk[1] = 0;
        wr_be16(&mut chunk[2..], LEN as u16);
        wr_be32(&mut chunk[4..], self.local_vtag);
        wr_be32(&mut chunk[8..], SCTP_DEFAULT_RWND);
        wr_be16(&mut chunk[12..], SCTP_MAX_STREAMS);
        wr_be16(&mut chunk[14..], SCTP_MAX_STREAMS);
        wr_be32(&mut chunk[16..], self.local_init_tsn);
        // State Cookie parameter (TLV).
        wr_be16(&mut chunk[20..], SCTP_PARAM_STATE_COOKIE);
        wr_be16(&mut chunk[22..], (4 + SCTP_COOKIE_SIZE) as u16);
        chunk[24..24 + SCTP_COOKIE_SIZE].copy_from_slice(&cookie);
        // RFC 3758 3.3.1: Forward-TSN-Supported parameter (type 0xC000, length 4).
        wr_be16(
            &mut chunk[24 + SCTP_COOKIE_SIZE..],
            SCTP_PARAM_FORWARD_TSN_SUPPORTED,
        );
        wr_be16(&mut chunk[26 + SCTP_COOKIE_SIZE..], 4);

        let _ = self.send_raw_packet(cb, peer_vtag, &chunk);
    }

    fn send_cookie_echo(&mut self, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        if self.peer_cookie_len == 0 || self.peer_cookie_len > self.peer_cookie.len() {
            return;
        }
        let mut chunk = [0u8; 4 + 512 + 4];
        let clen = 4 + self.peer_cookie_len;
        let padded = (clen + 3) & !3;
        chunk[0] = SCTP_CHUNK_COOKIE_ECHO;
        chunk[1] = 0;
        wr_be16(&mut chunk[2..], clen as u16);
        chunk[4..clen].copy_from_slice(&self.peer_cookie[..self.peer_cookie_len]);

        let _ = self.send_raw_packet(cb, self.peer_vtag, &chunk[..padded]);
        self.t1_active = true;
        self.t1_expire_ms = now_ms.wrapping_add(self.rto_ms);
    }

    fn send_cookie_ack(&mut self, cb: &mut dyn SctpCallbacks) {
        let mut chunk = [0u8; 4];
        chunk[0] = SCTP_CHUNK_COOKIE_ACK;
        chunk[1] = 0;
        wr_be16(&mut chunk[2..], 4);
        let _ = self.send_raw_packet(cb, self.peer_vtag, &chunk);
    }

    fn set_closed(&mut self) {
        self.state = SctpState::Closed;
        self.shared.established.store(false, Ordering::Release);
        self.shared.dc_open.store(false, Ordering::Release);
    }

    /// Starts the handshake: a client in the closed state sends INIT.
    pub fn start(&mut self, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        if self.cfg.is_client && self.state == SctpState::Closed {
            self.state = SctpState::CookieWait;
            self.send_init(now_ms, cb);
        }
    }

    /// Processes one SCTP packet received from DTLS.
    pub fn feed_packet(
        &mut self,
        pkt: &[u8],
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) -> Result<(), SctpError> {
        let len = pkt.len();
        if len < 16 {
            return Err(SctpError::InvalidArgument);
        }

        let rx_vtag = rd_be32(&pkt[4..]);
        let rx_crc = rd_le32(&pkt[8..]);
        let calc_crc = sctp_packet_crc32c(pkt);
        if rx_crc != calc_crc {
            return Err(SctpError::BadChecksum);
        }

        let mut off = 12usize;
        while off + 4 <= len {
            let ctype = pkt[off];
            let cflags = pkt[off + 1];
            let clen = rd_be16(&pkt[off + 2..]) as usize;
            if clen < 4 || off + clen > len {
                return Err(SctpError::MalformedChunk);
            }
            let body = &pkt[off + 4..off + clen];
            let body_len = body.len();

            match ctype {
                SCTP_CHUNK_INIT => {
                    if rx_vtag != 0 || body_len < 16 {
                        return Err(SctpError::Rejected);
                    }
                    let peer_vtag = rd_be32(&body[0..]);
                    let peer_rwnd = rd_be32(&body[4..]);
                    let peer_init_tsn = rd_be32(&body[12..]);
                    if peer_vtag == 0 {
                        return Err(SctpError::Rejected);
                    }
                    self.send_init_ack(peer_vtag, peer_init_tsn, peer_rwnd, now_ms, cb);
                }
                SCTP_CHUNK_INIT_ACK => {
                    if rx_vtag != self.local_vtag || body_len < 16 {
                        return Err(SctpError::Rejected);
                    }
                    if self.state == SctpState::CookieWait {
                        let peer_vtag = rd_be32(&body[0..]);
                        let peer_rwnd = rd_be32(&body[4..]);
                        let peer_init_tsn = rd_be32(&body[12..]);
                        if peer_vtag == 0 {
                            return Err(SctpError::Rejected);
                        }
                        // Find the State Cookie TLV (0x0007).
                        let mut poff = 16usize;
                        let mut cookie: Option<&[u8]> = None;
                        while poff + 4 <= body_len {
                            let ptype = rd_be16(&body[poff..]);
                            let plen = rd_be16(&body[poff + 2..]) as usize;
                            if plen < 4 || poff + plen > body_len {
                                break;
                            }
                            if ptype == SCTP_PARAM_STATE_COOKIE {
                                cookie = Some(&body[poff + 4..poff + plen]);
                                break;
                            }
                            let step = (plen + 3) & !3;
                            if step > body_len - poff {
                                break;
                            }
                            poff += step;
                        }
                        if let Some(c) = cookie {
                            if !c.is_empty() && c.len() <= self.peer_cookie.len() {
                                self.peer_vtag = peer_vtag;
                                self.peer_a_rwnd = if peer_rwnd > 0 {
                                    peer_rwnd
                                } else {
                                    SCTP_DEFAULT_RWND
                                };
                                self.peer_cum_tsn = peer_init_tsn.wrapping_sub(1);
                                self.has_peer_tsn = true;
                                self.peer_cookie[..c.len()].copy_from_slice(c);
                                self.peer_cookie_len = c.len();
                                self.state = SctpState::CookieEchoed;
                                self.send_cookie_echo(now_ms, cb);
                            }
                        }
                    }
                }
                SCTP_CHUNK_COOKIE_ECHO => {
                    if rx_vtag != self.local_vtag || body_len != SCTP_COOKIE_SIZE {
                        return Err(SctpError::Rejected);
                    }
                    if rd_be32(&body[0..]) != SCTP_COOKIE_MAGIC
                        || rd_be32(&body[4..]) != self.local_vtag
                    {
                        return Err(SctpError::Rejected);
                    }
                    let mut expected_mac = [0u8; 16];
                    if !compute_cookie_mac(&self.cookie_secret, body, &mut expected_mac) {
                        return Err(SctpError::Rejected); // fail closed
                    }
                    let mut diff = 0u8;
                    for i in 0..16 {
                        diff |= expected_mac[i] ^ body[32 + i];
                    }
                    if diff != 0 {
                        return Err(SctpError::Rejected);
                    }
                    let cookie_ts =
                        ((rd_be32(&body[24..]) as u64) << 32) | rd_be32(&body[28..]) as u64;
                    if now_ms < cookie_ts || (now_ms - cookie_ts) > 60_000 {
                        return Err(SctpError::Rejected);
                    }
                    if self.state != SctpState::Established {
                        self.peer_vtag = rd_be32(&body[8..]);
                        self.peer_cum_tsn = rd_be32(&body[16..]).wrapping_sub(1);
                        self.has_peer_tsn = true;
                        let rwnd = rd_be32(&body[20..]);
                        self.peer_a_rwnd = if rwnd > 0 { rwnd } else { SCTP_DEFAULT_RWND };
                        self.state = SctpState::Established;
                        self.t1_active = false;
                        self.shared.established.store(true, Ordering::Release);
                    }
                    self.send_cookie_ack(cb);
                    self.drain_user_queue(now_ms, cb);
                }
                SCTP_CHUNK_COOKIE_ACK => {
                    if rx_vtag != self.local_vtag {
                        return Err(SctpError::Rejected);
                    }
                    if self.state == SctpState::CookieEchoed {
                        self.state = SctpState::Established;
                        self.t1_active = false;
                        self.shared.established.store(true, Ordering::Release);
                        self.drain_user_queue(now_ms, cb);
                    }
                }
                SCTP_CHUNK_DATA => {
                    if rx_vtag != self.local_vtag {
                        return Err(SctpError::Rejected);
                    }
                    self.handle_data(cflags, body, now_ms, cb);
                }
                SCTP_CHUNK_SACK => {
                    if rx_vtag != self.local_vtag {
                        return Err(SctpError::Rejected);
                    }
                    self.handle_sack(body, now_ms, cb);
                }
                SCTP_CHUNK_FORWARD_TSN => {
                    if rx_vtag != self.local_vtag {
                        return Err(SctpError::Rejected);
                    }
                    self.handle_forward_tsn(body, now_ms, cb);
                }
                SCTP_CHUNK_HEARTBEAT => {
                    if rx_vtag != self.local_vtag {
                        return Err(SctpError::Rejected);
                    }
                    // Cap the HEARTBEAT ACK packet at 1120 bytes (under the 1200-byte DTLS
                    // payload limit); larger PMTU probes are dropped silently (RFC 4821).
                    let hlen = 4 + body_len;
                    let padded = (hlen + 3) & !3;
                    if 12 + padded <= 1120 {
                        let mut hb = [0u8; 1120];
                        hb[0] = SCTP_CHUNK_HEARTBEAT_ACK;
                        hb[1] = 0;
                        wr_be16(&mut hb[2..], hlen as u16);
                        hb[4..hlen].copy_from_slice(body);
                        let _ = self.send_raw_packet(cb, self.peer_vtag, &hb[..padded]);
                    }
                }
                SCTP_CHUNK_SHUTDOWN => {
                    if rx_vtag == self.local_vtag {
                        let ack = [SCTP_CHUNK_SHUTDOWN_ACK, 0, 0, 4];
                        let _ = self.send_raw_packet(cb, self.peer_vtag, &ack);
                        self.set_closed();
                    }
                }
                SCTP_CHUNK_SHUTDOWN_ACK => {
                    if rx_vtag == self.local_vtag {
                        let comp = [SCTP_CHUNK_SHUTDOWN_COMPLETE, 0, 0, 4];
                        let _ = self.send_raw_packet(cb, self.peer_vtag, &comp);
                        self.set_closed();
                    }
                }
                SCTP_CHUNK_ABORT => {
                    self.set_closed();
                    return Ok(());
                }
                _ => {}
            }

            let padded = (clen + 3) & !3;
            if padded > len - off {
                break;
            }
            off += padded;
        }

        Ok(())
    }

    /// Runs timers (T1 handshake, delayed SACK, T3-rtx) and sends queued data.
    pub fn tick(&mut self, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        // Handshake T1-init / T1-cookie retransmit.
        if self.t1_active && now_ms >= self.t1_expire_ms {
            if self.rto_ms < 1000 {
                self.rto_ms *= 2;
                if self.rto_ms > 1000 {
                    self.rto_ms = 1000;
                }
            }
            match self.state {
                SctpState::CookieWait => self.send_init(now_ms, cb),
                SctpState::CookieEchoed => self.send_cookie_echo(now_ms, cb),
                _ => self.t1_active = false,
            }
        }

        // Delayed SACK timer (20 ms).
        if self.sack_pending && now_ms >= self.sack_expire_ms {
            self.send_sack(cb);
        }

        // T3-rtx retransmission timer.
        if self.state == SctpState::Established && self.t3_active && now_ms >= self.t3_expire_ms {
            if self.tx_tail == self.tx_next_send {
                self.t3_active = false;
            } else {
                self.ssthresh = self.cwnd / 2;
                if self.ssthresh < 4 * SCTP_MAX_CHUNK_PAYLOAD as u32 {
                    self.ssthresh = 4 * SCTP_MAX_CHUNK_PAYLOAD as u32;
                }
                self.cwnd = 4 * SCTP_MAX_CHUNK_PAYLOAD as u32;

                let mut rtx_budget = 16;
                let mut idx = self.tx_tail;
                while idx != self.tx_next_send && rtx_budget > 0 {
                    let i = (idx & SCTP_TX_MASK) as usize;
                    if self.tx_chunks[i].sacked == 0 {
                        let _ = self.send_data_chunk(cb, &self.tx_chunks[i]);
                        let c = &mut self.tx_chunks[i];
                        c.send_ms = now_ms;
                        c.miss_indications = 0;
                        rtx_budget -= 1;
                    }
                    idx = idx.wrapping_add(1);
                }
                if self.rto_ms < 1000 {
                    self.rto_ms *= 2;
                    if self.rto_ms > 1000 {
                        self.rto_ms = 1000;
                    }
                }
                self.t3_expire_ms = now_ms.wrapping_add(self.rto_ms);
            }
        }

        self.drain_user_queue(now_ms, cb);
        self.flush_tx(now_ms, cb);
    }

    /// Thread-safe enqueue of a UTF-8 string message on the open channel; drained by tick.
    pub fn enqueue_text(&self, utf8: &[u8]) -> Result<(), SctpError> {
        self.shared.enqueue_text(utf8)
    }

    /// Sends a message right away on `stream_id` with `ppid` (used for DCEP and tests).
    pub fn send_message(
        &mut self,
        stream_id: u16,
        ppid: u32,
        data: &[u8],
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) -> Result<(), SctpError> {
        if self.state != SctpState::Established {
            return Err(SctpError::NotEstablished);
        }
        self.enqueue_chunks(stream_id, ppid, data, now_ms, cb)
    }

    /// True once the four-way handshake completed and until SHUTDOWN/ABORT.
    pub fn is_established(&self) -> bool {
        self.shared.is_established()
    }

    /// True once a data channel other than "mouse" (or any DCEP ACK) was seen.
    pub fn is_dc_open(&self) -> bool {
        self.shared.is_dc_open()
    }
}

impl Drop for Sctp {
    fn drop(&mut self) {
        zeroize(&mut self.cookie_secret);
    }
}
