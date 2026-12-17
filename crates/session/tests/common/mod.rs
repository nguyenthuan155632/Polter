//! Loopback viewer built from the leaf crates (STUN, DTLS client, SCTP client, SRTP), synthetic
//! media sources and RTP depacketizers for the session's end-to-end tests.
#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
#[cfg(target_os = "macos")]
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
#[cfg(target_os = "macos")]
use objc2_core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use polter_dtls::{Dtls, FeedResult};
use polter_media::{
    Callback, DataCallback, LabelCallback, MediaTransportOfferOptions, MediaTransportSession,
    PixelBuffer,
};
use polter_sctp::{Sctp, SctpCallbacks, SctpConfig};
use polter_srtp::Srtp;
use polter_stun::{process_message, write_binding_request, DatagramKind};

pub const PEER_UFRAG: &str = "Brws";
pub const PEER_PWD: &str = "browserIcePassword0123456";
pub const H264_PT: u8 = 102;
pub const H265_PT: u8 = 104;
pub const OPUS_PT: u8 = 111;
const PEER_RTCP_SSRC: u32 = 0x5045_4552;

/// Milliseconds since the first call.
pub fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Polls `pred` every 10 ms for up to `timeout_ms`.
pub fn wait_until(timeout_ms: u64, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = now_ms() + timeout_ms;
    loop {
        if pred() {
            return true;
        }
        if now_ms() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Text of the first line starting with `prefix` (after the prefix).
pub fn answer_field(sdp: &str, prefix: &str) -> Option<String> {
    let p = sdp.find(prefix)? + prefix.len();
    let rest = &sdp[p..];
    let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
    Some(rest[..end].to_owned()).filter(|v| !v.is_empty())
}

/// First `a=ssrc:` value of the answer (the video SSRC).
pub fn answer_video_ssrc(sdp: &str) -> u32 {
    let v = answer_field(sdp, "a=ssrc:").unwrap();
    v.split(' ').next().unwrap().parse().unwrap()
}

/// Address of the answer's first host candidate.
pub fn answer_candidate(sdp: &str) -> SocketAddr {
    let line = answer_field(sdp, "a=candidate:").unwrap();
    let f: Vec<&str> = line.split(' ').collect();
    format!("{}:{}", f[4], f[5]).parse().unwrap()
}

/// Browser-style offer: recvonly video (H.264 and H.265 with RTX), the `input` data channel
/// and, when `audio` is set, recvonly stereo Opus.
pub fn browser_offer(peer_port: u16, fp: &str, audio: bool, version: u32) -> String {
    let bundle = if audio { "0 1 2" } else { "0 1" };
    let mut sdp = format!(
        "v=0\r\n\
         o=- 4611731400430051336 {version} IN IP4 127.0.0.1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE {bundle}\r\n\
         a=extmap-allow-mixed\r\n\
         a=msid-semantic: WMS\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102 103 104 105\r\n\
         c=IN IP4 0.0.0.0\r\n\
         a=rtcp:9 IN IP4 0.0.0.0\r\n\
         a=candidate:3442447574 1 udp 2122260223 127.0.0.1 {peer_port} typ host generation 0 network-id 1\r\n\
         a=ice-ufrag:{PEER_UFRAG}\r\n\
         a=ice-pwd:{PEER_PWD}\r\n\
         a=ice-options:trickle\r\n\
         a=fingerprint:sha-256 {fp}\r\n\
         a=setup:actpass\r\n\
         a=mid:0\r\n\
         a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
         a=extmap:12 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtcp-rsize\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=rtcp-fb:102 goog-remb\r\n\
         a=rtcp-fb:102 transport-cc\r\n\
         a=rtcp-fb:102 ccm fir\r\n\
         a=rtcp-fb:102 nack\r\n\
         a=rtcp-fb:102 nack pli\r\n\
         a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n\
         a=rtpmap:103 rtx/90000\r\n\
         a=fmtp:103 apt=102\r\n\
         a=rtpmap:104 H265/90000\r\n\
         a=rtcp-fb:104 goog-remb\r\n\
         a=rtcp-fb:104 transport-cc\r\n\
         a=rtcp-fb:104 ccm fir\r\n\
         a=rtcp-fb:104 nack\r\n\
         a=rtcp-fb:104 nack pli\r\n\
         a=fmtp:104 level-id=153;profile-id=1;tier-flag=0;tx-mode=SRST\r\n\
         a=rtpmap:105 rtx/90000\r\n\
         a=fmtp:105 apt=104\r\n\
         m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
         c=IN IP4 0.0.0.0\r\n\
         a=ice-ufrag:{PEER_UFRAG}\r\n\
         a=ice-pwd:{PEER_PWD}\r\n\
         a=ice-options:trickle\r\n\
         a=fingerprint:sha-256 {fp}\r\n\
         a=setup:actpass\r\n\
         a=mid:1\r\n\
         a=sctp-port:5000\r\n\
         a=max-message-size:262144\r\n"
    );
    if audio {
        sdp.push_str(&format!(
            "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
             c=IN IP4 0.0.0.0\r\n\
             a=rtcp:9 IN IP4 0.0.0.0\r\n\
             a=ice-ufrag:{PEER_UFRAG}\r\n\
             a=ice-pwd:{PEER_PWD}\r\n\
             a=ice-options:trickle\r\n\
             a=fingerprint:sha-256 {fp}\r\n\
             a=setup:actpass\r\n\
             a=mid:2\r\n\
             a=recvonly\r\n\
             a=rtcp-mux\r\n\
             a=rtpmap:111 opus/48000/2\r\n\
             a=rtcp-fb:111 transport-cc\r\n\
             a=fmtp:111 minptime=10;useinbandfec=1;stereo=1\r\n"
        ));
    }
    sdp
}

/// What the viewer received so far.
#[derive(Default)]
pub struct PeerState {
    /// DTLS finished and SRTP is keyed.
    pub keyed: bool,
    /// The `input` channel is open.
    pub dc_open: bool,
    /// Data-channel messages from the host, in order.
    pub dc_msgs: Vec<Vec<u8>>,
    /// Unprotected video RTP packets (H.264 or H.265 payload type).
    pub video: Vec<Vec<u8>>,
    /// Unprotected Opus RTP packets.
    pub audio: Vec<Vec<u8>>,
    /// RTCP receiver reports sent.
    pub rr_sent: u32,
    /// STUN binding responses sent to the host's checks.
    pub stun_responses: usize,
}

enum Outgoing {
    Text(Vec<u8>),
    Binary(Vec<u8>),
    Pli,
}

struct PeerShared {
    state: Mutex<PeerState>,
    stop: AtomicBool,
    silent: AtomicBool,
    outbox: Mutex<VecDeque<Outgoing>>,
}

/// The viewer: owns its socket and DTLS until `start`, then runs on its own thread.
pub struct Peer {
    pub port: u16,
    pub fingerprint: String,
    pending: Option<(UdpSocket, Dtls)>,
    shared: Arc<PeerShared>,
    thread: Option<JoinHandle<()>>,
}

impl Default for Peer {
    fn default() -> Self {
        Self::new()
    }
}

impl Peer {
    /// Binds 127.0.0.1 and creates the DTLS client.
    pub fn new() -> Peer {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let port = sock.local_addr().unwrap().port();
        let dtls = Dtls::create().unwrap();
        Peer {
            port,
            fingerprint: dtls.fingerprint().to_owned(),
            pending: Some((sock, dtls)),
            shared: Arc::new(PeerShared {
                state: Mutex::new(PeerState::default()),
                stop: AtomicBool::new(false),
                silent: AtomicBool::new(false),
                outbox: Mutex::new(VecDeque::new()),
            }),
            thread: None,
        }
    }

    /// This viewer's offer.
    pub fn offer(&self, audio: bool, version: u32) -> String {
        browser_offer(self.port, &self.fingerprint, audio, version)
    }

    /// Starts ICE, DTLS, SCTP and the `input` channel against the host of `answer`.
    pub fn start(&mut self, answer: &str) {
        let (sock, dtls) = self.pending.take().expect("peer already started");
        let link = Link {
            server: answer_candidate(answer),
            srv_ufrag: answer_field(answer, "a=ice-ufrag:").unwrap(),
            srv_pwd: answer_field(answer, "a=ice-pwd:").unwrap(),
            srv_fp: answer_field(answer, "a=fingerprint:sha-256 ").unwrap(),
            video_ssrc: answer_video_ssrc(answer),
        };
        let shared = Arc::clone(&self.shared);
        self.thread = Some(std::thread::spawn(move || {
            run_peer(sock, dtls, link, shared)
        }));
    }

    /// Queues a text message for the host.
    pub fn send_text(&self, data: &[u8]) {
        lock(&self.shared.outbox).push_back(Outgoing::Text(data.to_vec()));
    }

    /// Queues a binary message for the host.
    pub fn send_binary(&self, data: &[u8]) {
        lock(&self.shared.outbox).push_back(Outgoing::Binary(data.to_vec()));
    }

    /// Queues an RTCP picture loss indication for the host's video stream.
    pub fn send_pli(&self) {
        lock(&self.shared.outbox).push_back(Outgoing::Pli);
    }

    /// Stops answering and sending anything, like a viewer whose network vanished.
    pub fn go_silent(&self) {
        self.shared.silent.store(true, Ordering::SeqCst);
    }

    /// Received state.
    pub fn state(&self) -> MutexGuard<'_, PeerState> {
        lock(&self.shared.state)
    }

    /// Waits up to `timeout_ms` for `pred` on the received state.
    pub fn wait(&self, timeout_ms: u64, pred: impl Fn(&PeerState) -> bool) -> bool {
        wait_until(timeout_ms, || pred(&self.state()))
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

struct Link {
    server: SocketAddr,
    srv_ufrag: String,
    srv_pwd: String,
    srv_fp: String,
    video_ssrc: u32,
}

fn flush_dtls(dtls: &mut Dtls, sock: &UdpSocket, server: SocketAddr) {
    while let Some(dg) = dtls.poll_transmit() {
        let _ = sock.send_to(&dg, server);
    }
}

struct PeerSctpCb<'a> {
    dtls: &'a mut Dtls,
    sock: &'a UdpSocket,
    server: SocketAddr,
    msgs: &'a mut Vec<Vec<u8>>,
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

    fn on_channel_message(&mut self, _stream_id: u16, _ppid: u32, data: &[u8]) {
        self.msgs.push(data.to_vec());
    }
}

fn srtp_keys(k: &polter_dtls::SrtpKeys) -> polter_srtp::SrtpKeys {
    polter_srtp::SrtpKeys {
        profile: k.profile,
        near_key: k.near_key,
        near_key_len: k.near_key_len,
        far_key: k.far_key,
        far_key_len: k.far_key_len,
    }
}

fn receiver_report(video_ssrc: u32) -> Vec<u8> {
    let mut b = vec![0x81, 201, 0, 7];
    b.extend_from_slice(&PEER_RTCP_SSRC.to_be_bytes());
    b.extend_from_slice(&video_ssrc.to_be_bytes());
    b.extend_from_slice(&[0u8; 20]);
    b
}

fn run_peer(sock: UdpSocket, mut dtls: Dtls, link: Link, shared: Arc<PeerShared>) {
    let server = link.server;
    let mut sctp = Sctp::create(
        &SctpConfig {
            near_port: 5000,
            far_port: 5000,
            is_initiator: true,
        },
        &mut |b: &mut [u8]| polter_srtp::random_bytes(b).is_ok(),
    )
    .unwrap();
    let mut srtp: Option<Srtp> = None;
    let mut msgs: Vec<Vec<u8>> = Vec::new();
    let mut dcep_sent = false;
    let mut last_rr_ms = 0u64;
    dtls.start(false, &link.srv_fp).unwrap();

    let mut req = [0u8; 256];
    let n = write_binding_request(
        &link.srv_ufrag,
        PEER_UFRAG,
        &link.srv_pwd,
        0x0102_0304_0506_0708,
        &[7u8; 12],
        &mut req,
    )
    .unwrap();
    sock.send_to(&req[..n], server).unwrap();
    let mut kicked = false;
    let mut rx = [0u8; 2048];

    while !shared.stop.load(Ordering::SeqCst) {
        let silent = shared.silent.load(Ordering::SeqCst);
        // Receive everything queued (the first read waits up to 5 ms).
        let mut datagrams = Vec::new();
        while let Ok((n, _)) = sock.recv_from(&mut rx) {
            datagrams.push(rx[..n].to_vec());
            sock.set_nonblocking(true).unwrap();
        }
        sock.set_nonblocking(false).unwrap();
        if silent {
            continue;
        }
        for mut pkt in datagrams {
            match DatagramKind::of(&pkt) {
                DatagramKind::Stun => {
                    let mut resp = [0u8; 256];
                    if let Ok(out) = process_message(
                        &pkt,
                        Some(&server),
                        PEER_UFRAG,
                        PEER_PWD,
                        &link.srv_ufrag,
                        "",
                        &[],
                        &mut resp,
                    ) {
                        if out.is_request() && out.reply_len() > 0 {
                            let _ = sock.send_to(&resp[..out.reply_len()], server);
                            lock(&shared.state).stun_responses += 1;
                        }
                    }
                    kicked = true;
                }
                DatagramKind::Dtls => {
                    let Ok(r) = dtls.feed_packet(&pkt, now_ms()) else {
                        continue;
                    };
                    flush_dtls(&mut dtls, &sock, server);
                    match r {
                        FeedResult::Connected(k) => {
                            srtp = Some(Srtp::create(&srtp_keys(&k)).unwrap());
                            lock(&shared.state).keyed = true;
                            let mut cb = PeerSctpCb {
                                dtls: &mut dtls,
                                sock: &sock,
                                server,
                                msgs: &mut msgs,
                            };
                            sctp.start(now_ms(), &mut cb);
                        }
                        FeedResult::AppData => {
                            let mut buf = [0u8; 1600];
                            while let Ok(n) = dtls.read_app_data(&mut buf) {
                                if n == 0 {
                                    break;
                                }
                                let mut cb = PeerSctpCb {
                                    dtls: &mut dtls,
                                    sock: &sock,
                                    server,
                                    msgs: &mut msgs,
                                };
                                let _ = sctp.feed_packet(&buf[..n], now_ms(), &mut cb);
                            }
                        }
                        FeedResult::Pending => {}
                    }
                }
                DatagramKind::Rtp => {
                    if let Some(s) = &srtp {
                        if let Ok(n) = s.unprotect_rtp(&mut pkt) {
                            pkt.truncate(n);
                            let pt = pkt[1] & 0x7F;
                            let mut st = lock(&shared.state);
                            if pt == OPUS_PT {
                                st.audio.push(pkt);
                            } else if pt == H264_PT || pt == H265_PT {
                                st.video.push(pkt);
                            }
                        }
                    }
                }
                DatagramKind::Rtcp | DatagramKind::Unknown => {}
            }
        }

        let now = now_ms();
        if srtp.is_none() {
            if kicked {
                let _ = dtls.tick(now);
                flush_dtls(&mut dtls, &sock, server);
            }
        } else {
            let mut cb = PeerSctpCb {
                dtls: &mut dtls,
                sock: &sock,
                server,
                msgs: &mut msgs,
            };
            if !dcep_sent && sctp.is_established() {
                let mut open = vec![0x03u8, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0];
                open.extend_from_slice(b"input");
                sctp.submit_message(0, 50, &open, now, &mut cb).unwrap();
                dcep_sent = true;
            }
            if sctp.is_dc_open() {
                let pending: Vec<Outgoing> = lock(&shared.outbox).drain(..).collect();
                for m in pending {
                    match m {
                        Outgoing::Text(t) if t.len() > 1024 => sctp.enqueue_text(&t).unwrap(),
                        Outgoing::Text(t) => sctp.submit_message(0, 51, &t, now, &mut cb).unwrap(),
                        Outgoing::Binary(b) => {
                            sctp.submit_message(0, 53, &b, now, &mut cb).unwrap()
                        }
                        Outgoing::Pli => {
                            let mut pli = vec![0x81, 206, 0, 2];
                            pli.extend_from_slice(&PEER_RTCP_SSRC.to_be_bytes());
                            pli.extend_from_slice(&link.video_ssrc.to_be_bytes());
                            let len = pli.len();
                            pli.resize(len + 32, 0);
                            if let Some(s) = &srtp {
                                if let Ok(n) = s.protect_rtcp(&mut pli, len) {
                                    let _ = cb.sock.send_to(&pli[..n], server);
                                }
                            }
                        }
                    }
                }
            }
            sctp.tick(now, &mut cb);
            if now >= last_rr_ms + 300 {
                last_rr_ms = now;
                let mut rr = receiver_report(link.video_ssrc);
                let len = rr.len();
                rr.resize(len + 32, 0);
                if let Some(s) = &srtp {
                    if let Ok(n) = s.protect_rtcp(&mut rr, len) {
                        let _ = sock.send_to(&rr[..n], server);
                        lock(&shared.state).rr_sent += 1;
                    }
                }
            }
        }
        let mut st = lock(&shared.state);
        st.dc_open = sctp.is_dc_open();
        st.dc_msgs.append(&mut msgs);
    }
}

/// Synthetic 48 kHz stereo tone: 440 Hz left, 660 Hz right.
pub struct ToneGenerator {
    frame: u64,
}

impl Default for ToneGenerator {
    fn default() -> Self {
        Self::new()
    }
}

impl ToneGenerator {
    pub fn new() -> ToneGenerator {
        ToneGenerator { frame: 0 }
    }

    /// One 10 ms chunk (480 frames, 960 interleaved samples).
    pub fn chunk_10ms(&mut self) -> Vec<i16> {
        let mut out = Vec::with_capacity(960);
        for _ in 0..480 {
            let t = self.frame as f64 / 48_000.0;
            let l = (t * 440.0 * std::f64::consts::TAU).sin() * 0.5;
            let r = (t * 660.0 * std::f64::consts::TAU).sin() * 0.5;
            out.push((l * 32767.0) as i16);
            out.push((r * 32767.0) as i16);
            self.frame += 1;
        }
        out
    }
}

/// A new BGRX frame with a pattern that moves with `frame_no`.
#[cfg(not(target_os = "macos"))]
pub fn synthetic_frame(width: usize, height: usize, frame_no: u64) -> PixelBuffer {
    let mut bytes = vec![0u8; width * height * 4];
    for (i, px) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((i % width) as u64, (i / width) as u64);
        let v = ((x + y * 3 + frame_no * 8) & 0xFF) as u8;
        px.copy_from_slice(&[v, (x ^ y).wrapping_add(frame_no) as u8, 255 - v, 0]);
    }
    PixelBuffer::from_bgrx(width, height, width * 4, std::sync::Arc::new(bytes))
}

/// A new IOSurface-backed NV12 (video range) frame with a pattern that moves with `frame_no`.
#[cfg(target_os = "macos")]
pub fn synthetic_frame(width: usize, height: usize, frame_no: u64) -> PixelBuffer {
    // SAFETY: Reading an immutable CoreVideo constant.
    let iosurface_key: &CFString = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
    let empty = CFDictionary::<CFString, CFType>::empty();
    let empty_ref: &CFType = &empty;
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&[iosurface_key], &[empty_ref]);
    let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
    // SAFETY: Valid attributes and out-pointer.
    let rc = unsafe {
        CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            Some(attrs.as_opaque()),
            NonNull::from(&mut out),
        )
    };
    assert_eq!(rc, 0, "CVPixelBufferCreate failed");
    // SAFETY: Created with a +1 retain count.
    let buffer = unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) };
    // SAFETY: The buffer is ours and locked while its planes are written.
    unsafe {
        assert_eq!(
            CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0)),
            0
        );
        for plane in 0..2 {
            let base = CVPixelBufferGetBaseAddressOfPlane(&buffer, plane).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRowOfPlane(&buffer, plane);
            let rows = CVPixelBufferGetHeightOfPlane(&buffer, plane);
            let cols = CVPixelBufferGetWidthOfPlane(&buffer, plane) * (plane + 1);
            for y in 0..rows {
                let row = std::slice::from_raw_parts_mut(base.add(y * stride), cols);
                for (x, px) in row.iter_mut().enumerate() {
                    *px = if plane == 0 {
                        let v = (x as u64 + y as u64 * 3 + frame_no * 8) & 0xFF;
                        (16 + v * 219 / 255) as u8
                    } else {
                        (64 + ((x as u64 ^ y as u64).wrapping_add(frame_no) & 0x7F)) as u8
                    };
                }
            }
        }
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
    }
    PixelBuffer::new(buffer)
}

/// Header length of an RTP packet including its extension block.
pub fn rtp_header_len(p: &[u8]) -> usize {
    let cc = usize::from(p[0] & 0x0F);
    let mut h = 12 + 4 * cc;
    if p[0] & 0x10 != 0 {
        let words = usize::from(u16::from_be_bytes([p[h + 2], p[h + 3]]));
        h += 4 + 4 * words;
    }
    h
}

pub fn rtp_seq(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[2], p[3]])
}

pub fn rtp_ts(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[4], p[5], p[6], p[7]])
}

pub fn rtp_marker(p: &[u8]) -> bool {
    p[1] & 0x80 != 0
}

/// RFC 6184 single NAL, STAP-A and FU-A payloads to NAL units.
pub fn depacketize_h264(pkts: &[&Vec<u8>]) -> Vec<Vec<u8>> {
    let mut nals = Vec::new();
    let mut fu: Option<Vec<u8>> = None;
    for p in pkts {
        let pay = &p[rtp_header_len(p)..];
        match pay[0] & 0x1F {
            24 => {
                let mut off = 1;
                while off + 2 <= pay.len() {
                    let len = usize::from(u16::from_be_bytes([pay[off], pay[off + 1]]));
                    nals.push(pay[off + 2..off + 2 + len].to_vec());
                    off += 2 + len;
                }
            }
            28 => {
                let (ind, hdr) = (pay[0], pay[1]);
                if hdr & 0x80 != 0 {
                    fu = Some(vec![(ind & 0xE0) | (hdr & 0x1F)]);
                }
                let buf = fu.as_mut().expect("FU-A continuation without start");
                buf.extend_from_slice(&pay[2..]);
                if hdr & 0x40 != 0 {
                    nals.push(fu.take().unwrap());
                }
            }
            _ => nals.push(pay.to_vec()),
        }
    }
    assert!(fu.is_none(), "unterminated FU-A");
    nals
}

/// RFC 7798 single NAL, AP and FU payloads to NAL units.
pub fn depacketize_h265(pkts: &[&Vec<u8>]) -> Vec<Vec<u8>> {
    let mut nals = Vec::new();
    let mut fu: Option<Vec<u8>> = None;
    for p in pkts {
        let pay = &p[rtp_header_len(p)..];
        match (pay[0] >> 1) & 0x3F {
            48 => {
                let mut off = 2;
                while off + 2 <= pay.len() {
                    let len = usize::from(u16::from_be_bytes([pay[off], pay[off + 1]]));
                    nals.push(pay[off + 2..off + 2 + len].to_vec());
                    off += 2 + len;
                }
            }
            49 => {
                let fu_hdr = pay[2];
                if fu_hdr & 0x80 != 0 {
                    let t = fu_hdr & 0x3F;
                    fu = Some(vec![(pay[0] & 0x81) | (t << 1), pay[1]]);
                }
                let buf = fu.as_mut().expect("FU continuation without start");
                buf.extend_from_slice(&pay[3..]);
                if fu_hdr & 0x40 != 0 {
                    nals.push(fu.take().unwrap());
                }
            }
            _ => nals.push(pay.to_vec()),
        }
    }
    assert!(fu.is_none(), "unterminated FU");
    nals
}

/// Video packets grouped into frames by RTP timestamp, each frame in sequence order; only
/// frames whose packets are all present (contiguous sequence ending with a marker).
pub fn complete_frames(video: &[Vec<u8>]) -> Vec<(u32, Vec<&Vec<u8>>)> {
    let mut by_seq: BTreeMap<u16, &Vec<u8>> = BTreeMap::new();
    for p in video {
        by_seq.insert(rtp_seq(p), p);
    }
    let mut frames: Vec<(u32, Vec<&Vec<u8>>)> = Vec::new();
    for p in by_seq.values() {
        let ts = rtp_ts(p);
        match frames.last_mut() {
            Some((t, pkts)) if *t == ts => pkts.push(p),
            _ => frames.push((ts, vec![p])),
        }
    }
    frames.retain(|(_, pkts)| {
        let contiguous = pkts
            .windows(2)
            .all(|w| rtp_seq(w[1]) == rtp_seq(w[0]).wrapping_add(1));
        contiguous && pkts.last().is_some_and(|p| rtp_marker(p))
    });
    frames
}

/// Engine callbacks recorded by a test.
#[derive(Default)]
pub struct Recorded {
    pub connected: Mutex<u32>,
    pub disconnected: Mutex<u32>,
    pub dc_labels: Mutex<Vec<String>>,
    pub dc_msgs: Mutex<Vec<Vec<u8>>>,
    pub keyframe_requests: Mutex<u32>,
}

/// Installs recording callbacks on `session`.
pub fn record(session: &dyn MediaTransportSession) -> Arc<Recorded> {
    let rec = Arc::new(Recorded::default());
    let r = Arc::clone(&rec);
    let on_connected: Callback = Arc::new(move || *lock(&r.connected) += 1);
    session.set_on_connected(Some(on_connected));
    let r = Arc::clone(&rec);
    let on_disconnected: Callback = Arc::new(move || *lock(&r.disconnected) += 1);
    session.set_on_disconnected(Some(on_disconnected));
    let r = Arc::clone(&rec);
    let on_open: LabelCallback = Arc::new(move |l: &str| lock(&r.dc_labels).push(l.to_owned()));
    session.set_on_data_channel_open(Some(on_open));
    let r = Arc::clone(&rec);
    let on_msg: DataCallback = Arc::new(move |d: &[u8]| lock(&r.dc_msgs).push(d.to_vec()));
    session.set_on_data_channel_message(Some(on_msg));
    let r = Arc::clone(&rec);
    let on_kf: Callback = Arc::new(move || *lock(&r.keyframe_requests) += 1);
    session.set_on_keyframe_request(Some(on_kf));
    rec
}

impl Recorded {
    pub fn connected(&self) -> u32 {
        *lock(&self.connected)
    }
    pub fn disconnected(&self) -> u32 {
        *lock(&self.disconnected)
    }
    pub fn dc_msgs(&self) -> Vec<Vec<u8>> {
        lock(&self.dc_msgs).clone()
    }
    pub fn dc_labels(&self) -> Vec<String> {
        lock(&self.dc_labels).clone()
    }
}

/// Offer options like the engine builds them for a loopback viewer.
pub fn offer_options(sdp: String, codec: &str, fps: i64) -> MediaTransportOfferOptions {
    let mut o = MediaTransportOfferOptions::new(sdp, fps, vec!["127.0.0.1".to_string()]);
    o.max_bitrate_mbps = Some(25);
    o.codec = Some(codec.to_string());
    o.preferred_codec = Some(codec.to_string());
    o.direct = true;
    o
}

/// A connected session and its viewer.
pub struct Harness {
    pub session: Arc<dyn MediaTransportSession>,
    pub peer: Peer,
    pub rec: Arc<Recorded>,
    pub limits: polter_media::CaptureLimits,
    pub answer: String,
}

/// Creates a session, negotiates the viewer's offer and waits until both sides are connected
/// and the `input` channel is open on both.
pub fn connect(
    backend: &dyn polter_media::MediaTransportBackend,
    codec: &str,
    audio: bool,
) -> Harness {
    let session = backend.make_session().unwrap();
    let rec = record(session.as_ref());
    let mut peer = Peer::new();
    let options = offer_options(peer.offer(audio, 2), codec, 30);
    let mut negotiated = None;
    let mut negotiated_before_connected = false;
    let r = Arc::clone(&rec);
    let answer = session
        .negotiate_offer(&options, &mut |limits| {
            negotiated = Some(limits);
            negotiated_before_connected = r.connected() == 0;
            Ok(())
        })
        .unwrap();
    let limits = negotiated.expect("on_negotiated was not invoked");
    assert!(negotiated_before_connected);
    assert!(limits.block_edge > 0 && limits.frame_budget > 0);
    assert!(limits.rate_budget > 0);
    assert_eq!(limits, answer.capture_limits);
    peer.start(&answer.sdp);
    assert!(
        peer.wait(5000, |s| s.keyed && s.dc_open),
        "viewer failed to connect"
    );
    assert!(
        wait_until(5000, || rec.connected() == 1 && !rec.dc_labels().is_empty()),
        "session failed to connect"
    );
    Harness {
        session,
        peer,
        rec,
        limits,
        answer: answer.sdp,
    }
}

/// Pushes `count` synthetic frames at `fps` (the first one a forced key frame); returns the
/// presentation timestamps used.
pub fn push_frames(
    session: &dyn MediaTransportSession,
    width: usize,
    height: usize,
    fps: u64,
    count: u64,
    first_no: u64,
) -> Vec<i64> {
    let interval = Duration::from_nanos(1_000_000_000 / fps);
    let mut pts = Vec::new();
    for i in 0..count {
        let frame = synthetic_frame(width, height, first_no + i);
        let ts = polter_media::clock::monotonic_host_ns();
        session.push_video_frame(&frame, ts, i == 0 && first_no == 0);
        pts.push(ts);
        std::thread::sleep(interval);
    }
    pts
}
