//! DTLS 1.2 endpoint of the WebRTC engine (RFC 6347) with DTLS-SRTP key export (RFC 5764).
//!
//! Sans-IO: datagrams go in through [`Dtls::feed_packet`], datagrams to send come out of
//! [`Dtls::poll_transmit`], and the current time in milliseconds is passed to the calls that
//! run handshake timers. After every call, drain [`Dtls::poll_transmit`].
//!
//! Supported set: TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 only, curve secp256r1 only,
//! signature ecdsa_secp256r1_sha256 only, extended master secret (RFC 7627) when the peer offers
//! it, secure renegotiation signalling (no renegotiation), `use_srtp` with
//! SRTP_AES128_CM_HMAC_SHA1_80. The local certificate is a self-signed ECDSA P-256 one; the
//! peer certificate is authenticated only by its SHA-256 fingerprint from SDP.
#![deny(unsafe_op_in_unsafe_fn)]

mod cert;
mod crypto;
#[cfg(target_os = "linux")]
mod linux;
mod record;

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{DerSignature, SigningKey, VerifyingKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};

use crate::crypto::{ct_eq, prf, random_bytes, sha256, wipe};
use crate::record::{
    parse_record, Cipher, Record, ReplayWindow, CT_ALERT, CT_APPLICATION_DATA,
    CT_CHANGE_CIPHER_SPEC, CT_HANDSHAKE, DTLS12, EXPLICIT_NONCE_LEN, GCM_TAG_LEN, HS_HDR_LEN,
    REC_HDR_LEN,
};

/// DTLS-SRTP protection profile SRTP_AES128_CM_HMAC_SHA1_80 (RFC 5764).
pub const SRTP_AES128_CM_HMAC_SHA1_80: u16 = 0x0001;
/// Datagram size limit (path MTU) used for every outgoing datagram.
pub const MTU: usize = 1200;
/// Largest application data payload one call to [`Dtls::write_app_data`] accepts.
pub const MAX_APP_DATA_LEN: usize = MTU - REC_HDR_LEN - EXPLICIT_NONCE_LEN - GCM_TAG_LEN;

const RX_QUEUE_CAP: usize = 32;
const RX_PKT_MAX: usize = 2048;
const CH_REASM_MAX: usize = 8192;
const HS_MSG_MAX: usize = 16384;
const PENDING_TX_MAX: usize = 1500;
const HS_TIMEOUT_MIN_MILLIS: u64 = 250;
const HS_TIMEOUT_MAX_MILLIS: u64 = 16000;
const MAX_FUTURE_RECORDS: usize = 8;
const MAX_FUTURE_MESSAGES: u16 = 16;

const SUITE_ECDHE_ECDSA_AES128_GCM_SHA256: u16 = 0xC02B;
const SUITE_EMPTY_RENEGOTIATION_INFO_SCSV: u16 = 0x00FF;
const GROUP_SECP256R1: u16 = 23;
const SIG_ECDSA_SECP256R1_SHA256: u16 = 0x0403;
const CERT_TYPE_ECDSA_SIGN: u8 = 64;

const EXT_SUPPORTED_GROUPS: u16 = 10;
const EXT_EC_POINT_FORMATS: u16 = 11;
const EXT_SIGNATURE_ALGORITHMS: u16 = 13;
const EXT_USE_SRTP: u16 = 14;
const EXT_EXTENDED_MASTER_SECRET: u16 = 23;
const EXT_RENEGOTIATION_INFO: u16 = 0xFF01;

const HT_CLIENT_HELLO: u8 = 1;
const HT_SERVER_HELLO: u8 = 2;
const HT_HELLO_VERIFY_REQUEST: u8 = 3;
const HT_CERTIFICATE: u8 = 11;
const HT_SERVER_KEY_EXCHANGE: u8 = 12;
const HT_CERTIFICATE_REQUEST: u8 = 13;
const HT_SERVER_HELLO_DONE: u8 = 14;
const HT_CERTIFICATE_VERIFY: u8 = 15;
const HT_CLIENT_KEY_EXCHANGE: u8 = 16;
const HT_FINISHED: u8 = 20;

const ALERT_LEVEL_WARNING: u8 = 1;
const ALERT_LEVEL_FATAL: u8 = 2;
const ALERT_CLOSE_NOTIFY: u8 = 0;
const ALERT_UNEXPECTED_MESSAGE: u8 = 10;
const ALERT_HANDSHAKE_FAILURE: u8 = 40;
const ALERT_BAD_CERTIFICATE: u8 = 42;
const ALERT_ILLEGAL_PARAMETER: u8 = 47;
const ALERT_DECODE_ERROR: u8 = 50;
const ALERT_DECRYPT_ERROR: u8 = 51;
const ALERT_PROTOCOL_VERSION: u8 = 70;
const ALERT_INTERNAL_ERROR: u8 = 80;
/// Marks a fatal handshake error for which no alert is sent.
const NO_ALERT: u8 = 255;

/// Result of handshake processing: the error is the fatal alert to send ([`NO_ALERT`] for none).
type HsResult<T> = Result<T, u8>;

/// Errors of the DTLS endpoint; [`DtlsError::code`] gives the numeric code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtlsError {
    /// Not started, already failed, not connected, or an empty buffer (code -1).
    InvalidState,
    /// Outbound application data larger than one record; the session stays usable (code -1).
    TooLarge,
    /// The certificate or key could not be generated (creation failed).
    CertificateGeneration,
    /// Handshake failed: protocol error, fatal alert, or retransmission timeout (code -2).
    Handshake,
    /// The peer sent no certificate (code -3).
    NoPeerCertificate,
    /// The peer certificate does not match the expected SHA-256 fingerprint (code -4).
    FingerprintMismatch,
    /// No SRTP_AES128_CM_HMAC_SHA1_80 profile was negotiated (code -5).
    SrtpProfile,
    /// The master secret was not available for export (code -6).
    NoKeyingMaterial,
    /// The keying material exporter failed (code -7).
    Exporter,
    /// The peer sent close_notify (code -10).
    PeerClosed,
    /// The peer sent a fatal alert or the record layer failed after the handshake (code -11).
    Read,
}

impl DtlsError {
    /// Numeric code of this error.
    pub fn code(self) -> i32 {
        match self {
            DtlsError::InvalidState | DtlsError::TooLarge | DtlsError::CertificateGeneration => -1,
            DtlsError::Handshake => -2,
            DtlsError::NoPeerCertificate => -3,
            DtlsError::FingerprintMismatch => -4,
            DtlsError::SrtpProfile => -5,
            DtlsError::NoKeyingMaterial => -6,
            DtlsError::Exporter => -7,
            DtlsError::PeerClosed => -10,
            DtlsError::Read => -11,
        }
    }
}

impl fmt::Display for DtlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            DtlsError::InvalidState => "invalid DTLS state or argument",
            DtlsError::TooLarge => "application data too large for one DTLS record",
            DtlsError::CertificateGeneration => "certificate generation failed",
            DtlsError::Handshake => "DTLS handshake failed",
            DtlsError::NoPeerCertificate => "peer sent no certificate",
            DtlsError::FingerprintMismatch => "peer certificate fingerprint mismatch",
            DtlsError::SrtpProfile => "no SRTP protection profile negotiated",
            DtlsError::NoKeyingMaterial => "no keying material",
            DtlsError::Exporter => "keying material export failed",
            DtlsError::PeerClosed => "peer closed the DTLS session",
            DtlsError::Read => "DTLS read failed",
        };
        f.write_str(s)
    }
}

impl std::error::Error for DtlsError {}

/// SRTP master keys exported after the handshake (RFC 5764 section 4.2).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SrtpKeys {
    /// Negotiated profile, [`SRTP_AES128_CM_HMAC_SHA1_80`].
    pub profile: u16,
    /// Local master key (16 bytes) followed by local master salt (14 bytes).
    pub near_key: [u8; 32],
    /// Used length of `near_key` (key + salt).
    pub near_key_len: usize,
    /// Remote master key (16 bytes) followed by remote master salt (14 bytes).
    pub far_key: [u8; 32],
    /// Used length of `far_key` (key + salt).
    pub far_key_len: usize,
}

impl fmt::Debug for SrtpKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtpKeys")
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

/// Outcome of [`Dtls::feed_packet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedResult {
    /// Datagram consumed or discarded; handshake still running (code 0).
    Pending,
    /// The handshake completed with this datagram (code 1).
    Connected(SrtpKeys),
    /// Post-handshake datagram queued; drain it with [`Dtls::read_app_data`] (code 2).
    AppData,
}

impl FeedResult {
    /// Numeric code of this outcome.
    pub fn code(&self) -> i32 {
        match self {
            FeedResult::Pending => 0,
            FeedResult::Connected(_) => 1,
            FeedResult::AppData => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Client: ClientHello not sent yet. Server: waiting for the ClientHello.
    Idle,
    WaitServerHello,
    WaitServerCert,
    WaitServerKeyExchange,
    WaitCertReqOrDone,
    WaitServerHelloDone,
    WaitClientCert,
    WaitClientKeyExchange,
    WaitCertVerify,
    WaitCcs,
    WaitFinished,
    Done,
}

/// A handshake message being reassembled from fragments.
struct Partial {
    handshake_kind: u8,
    total: usize,
    body: Vec<u8>,
    bitmap: Vec<u8>,
    received: usize,
    epoch: u16,
}

impl Partial {
    fn new(handshake_kind: u8, total: usize, epoch: u16) -> Partial {
        Partial {
            handshake_kind,
            total,
            body: vec![0; total],
            bitmap: vec![0; total.div_ceil(8)],
            received: 0,
            epoch,
        }
    }

    fn add(&mut self, off: usize, frag: &[u8]) {
        self.body[off..off + frag.len()].copy_from_slice(frag);
        for i in off..off + frag.len() {
            let mask = 1u8 << (i & 7);
            if self.bitmap[i >> 3] & mask == 0 {
                self.bitmap[i >> 3] |= mask;
                self.received += 1;
            }
        }
    }

    fn complete(&self) -> bool {
        self.received == self.total
    }
}

/// One entry of an outgoing flight, kept for retransmission.
enum FlightMsg {
    /// A full handshake message (12-byte header, unfragmented) and the epoch it is sent in.
    Handshake { epoch: u16, msg: Vec<u8> },
    /// ChangeCipherSpec, always in epoch 0.
    Ccs,
}

/// Per-handshake state.
struct Handshake {
    state: State,
    transcript: Vec<u8>,
    client_nonce: [u8; 32],
    server_nonce: [u8; 32],
    cookie: Vec<u8>,
    ems: bool,
    srtp_profile: u16,
    cert_requested: bool,
    far_certificate: Option<Vec<u8>>,
    far_public_key: Option<VerifyingKey>,
    ecdh: Option<SecretKey>,
    peer_ecdh: Option<PublicKey>,
    master: [u8; 48],
    send_seq: u16,
    recv_seq: u16,
    prev_flight_last: Option<u16>,
    partial: BTreeMap<u16, Partial>,
    ch_min_rec_seq: u64,
    ccs_received: bool,
    future: Vec<Vec<u8>>,
    flight: Vec<FlightMsg>,
    rto_millis: u64,
    deadline: Option<u64>,
}

impl Handshake {
    fn new() -> Handshake {
        Handshake {
            state: State::Idle,
            transcript: Vec::new(),
            client_nonce: [0; 32],
            server_nonce: [0; 32],
            cookie: Vec::new(),
            ems: false,
            srtp_profile: 0,
            cert_requested: false,
            far_certificate: None,
            far_public_key: None,
            ecdh: None,
            peer_ecdh: None,
            master: [0; 48],
            send_seq: 0,
            recv_seq: 0,
            prev_flight_last: None,
            partial: BTreeMap::new(),
            ch_min_rec_seq: 0,
            ccs_received: false,
            future: Vec::new(),
            flight: Vec::new(),
            rto_millis: HS_TIMEOUT_MIN_MILLIS,
            deadline: None,
        }
    }

    /// Appends a message to the handshake transcript in its unfragmented form.
    fn append(&mut self, handshake_kind: u8, seq: u16, body: &[u8]) {
        let msg = hs_msg(handshake_kind, seq, body);
        self.transcript.extend_from_slice(&msg);
    }

    /// Records that the peer's flight ending with message `seq` is complete.
    fn peer_flight_done(&mut self, seq: u16) {
        self.prev_flight_last = Some(seq);
        self.deadline = None;
        self.rto_millis = HS_TIMEOUT_MIN_MILLIS;
    }

    fn next_send_seq(&mut self) -> u16 {
        let s = self.send_seq;
        self.send_seq = self.send_seq.wrapping_add(1);
        s
    }
}

impl Drop for Handshake {
    fn drop(&mut self) {
        wipe(&mut self.master);
    }
}

/// Record layer state.
#[derive(Default)]
struct RecordLayer {
    cipher: Option<Cipher>,
    read_epoch: u16,
    write_epoch: u16,
    write_seq: [u64; 2],
    replay: [ReplayWindow; 2],
}

impl RecordLayer {
    fn upcoming_seqno(&mut self, epoch: u16) -> u64 {
        let e = usize::from(epoch.min(1));
        let s = self.write_seq[e];
        self.write_seq[e] += 1;
        s
    }
}

/// One DTLS 1.2 endpoint with its self-signed certificate.
pub struct Dtls {
    cert_der: Vec<u8>,
    key: SigningKey,
    near_digest: String,
    pinned_digest: String,
    started: bool,
    as_server: bool,
    connected: bool,
    failed: bool,
    inbound_queue: VecDeque<Vec<u8>>,
    rx_current: Vec<u8>,
    rx_off: usize,
    app_pending: Vec<u8>,
    app_off: usize,
    tx_queue: VecDeque<Vec<u8>>,
    hs: Option<Box<Handshake>>,
    rl: RecordLayer,
    now_millis: u64,
}

impl fmt::Debug for Dtls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dtls")
            .field("fingerprint", &self.near_digest)
            .field("is_server", &self.as_server)
            .field("connected", &self.connected)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

/// Builds a full, unfragmented DTLS handshake message.
fn hs_msg(handshake_kind: u8, seq: u16, body: &[u8]) -> Vec<u8> {
    let len = u24(body.len());
    let s = seq.to_be_bytes();
    let mut m = Vec::with_capacity(HS_HDR_LEN + body.len());
    m.push(handshake_kind);
    m.extend_from_slice(&len);
    m.extend_from_slice(&s);
    m.extend_from_slice(&[0, 0, 0]);
    m.extend_from_slice(&len);
    m.extend_from_slice(body);
    m
}

fn u24(v: usize) -> [u8; 3] {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

fn get_u24(b: &[u8]) -> usize {
    (usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2])
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// Bounds-checked reader over a handshake message body.
struct Reader<'a> {
    b: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b }
    }

    fn remaining(&self) -> usize {
        self.b.len()
    }

    fn take(&mut self, n: usize) -> HsResult<&'a [u8]> {
        if n > self.b.len() {
            return Err(ALERT_DECODE_ERROR);
        }
        let (head, tail) = self.b.split_at(n);
        self.b = tail;
        Ok(head)
    }

    fn u8(&mut self) -> HsResult<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> HsResult<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn vec8(&mut self) -> HsResult<&'a [u8]> {
        let n = usize::from(self.u8()?);
        self.take(n)
    }

    fn vec16(&mut self) -> HsResult<&'a [u8]> {
        let n = usize::from(self.u16()?);
        self.take(n)
    }

    fn vec24(&mut self) -> HsResult<&'a [u8]> {
        let b = self.take(3)?;
        let n = get_u24(b);
        self.take(n)
    }

    fn end(&self) -> HsResult<()> {
        if self.b.is_empty() {
            Ok(())
        } else {
            Err(ALERT_DECODE_ERROR)
        }
    }
}

/// Serialises `flight` into datagrams of at most [`MTU`] bytes, fragmenting handshake messages
/// that do not fit in the space left in the current datagram.
fn transmit(flight: &[FlightMsg], rl: &mut RecordLayer, out: &mut VecDeque<Vec<u8>>) {
    let mut dg: Vec<u8> = Vec::new();
    for m in flight {
        match m {
            FlightMsg::Ccs => {
                if dg.len() + REC_HDR_LEN + 1 > MTU {
                    out.push_back(std::mem::take(&mut dg));
                }
                let seq = rl.upcoming_seqno(0);
                record::write_plain(&mut dg, CT_CHANGE_CIPHER_SPEC, seq, &[1]);
                rl.write_epoch = 1;
            }
            FlightMsg::Handshake { epoch, msg } => {
                let overhead = REC_HDR_LEN
                    + if *epoch == 0 {
                        0
                    } else {
                        EXPLICIT_NONCE_LEN + GCM_TAG_LEN
                    };
                let body = &msg[HS_HDR_LEN..];
                let total = body.len();
                let mut off = 0usize;
                loop {
                    let room = MTU.saturating_sub(dg.len() + overhead);
                    if room < HS_HDR_LEN || (room == HS_HDR_LEN && total != 0) {
                        if dg.is_empty() {
                            return;
                        }
                        out.push_back(std::mem::take(&mut dg));
                        continue;
                    }
                    let n = (total - off).min(room - HS_HDR_LEN);
                    let mut frag = Vec::with_capacity(HS_HDR_LEN + n);
                    frag.extend_from_slice(&msg[..6]);
                    frag.extend_from_slice(&u24(off));
                    frag.extend_from_slice(&u24(n));
                    frag.extend_from_slice(&body[off..off + n]);
                    let seq = rl.upcoming_seqno(*epoch);
                    if *epoch == 0 {
                        record::write_plain(&mut dg, CT_HANDSHAKE, seq, &frag);
                    } else if let Some(c) = &rl.cipher {
                        let _ = c.seal(&mut dg, CT_HANDSHAKE, *epoch, seq, &frag);
                    }
                    off += n;
                    if off >= total {
                        break;
                    }
                }
            }
        }
    }
    if !dg.is_empty() {
        out.push_back(dg);
    }
}

/// Generates an ephemeral P-256 key from the system random source.
fn generate_ephemeral() -> HsResult<SecretKey> {
    for _ in 0..8 {
        let mut d = [0u8; 32];
        random_bytes(&mut d);
        let k = SecretKey::from_slice(&d);
        wipe(&mut d);
        if let Ok(k) = k {
            return Ok(k);
        }
    }
    Err(ALERT_INTERNAL_ERROR)
}

/// Uncompressed SEC1 encoding of a public key (65 bytes).
fn encode_point(pk: &PublicKey) -> Vec<u8> {
    pk.to_sec1_point(false).as_bytes().to_vec()
}

/// Parses an uncompressed P-256 point.
fn decode_point(point: &[u8]) -> HsResult<PublicKey> {
    if point.len() != 65 || point[0] != 0x04 {
        return Err(ALERT_ILLEGAL_PARAMETER);
    }
    PublicKey::from_sec1_bytes(point).map_err(|_| ALERT_ILLEGAL_PARAMETER)
}

/// Body of a Certificate message holding `der` as the only certificate.
fn certificate_body(der: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(der.len() + 6);
    b.extend_from_slice(&u24(der.len() + 3));
    b.extend_from_slice(&u24(der.len()));
    b.extend_from_slice(der);
    b
}

/// Parses a Certificate message body; returns the leaf certificate, `None` for an empty list.
fn parse_certificate_list(body: &[u8]) -> HsResult<Option<Vec<u8>>> {
    let mut r = Reader::new(body);
    let list = r.vec24()?;
    r.end()?;
    if list.is_empty() {
        return Ok(None);
    }
    let mut lr = Reader::new(list);
    let leaf = lr.vec24()?;
    while lr.remaining() > 0 {
        lr.vec24()?;
    }
    if leaf.is_empty() {
        return Err(ALERT_DECODE_ERROR);
    }
    Ok(Some(leaf.to_vec()))
}

/// Signs `msg` with ECDSA P-256 / SHA-256 and returns the DER signature.
fn sign(key: &SigningKey, msg: &[u8]) -> HsResult<Vec<u8>> {
    let sig: DerSignature = key.try_sign(msg).map_err(|_| ALERT_INTERNAL_ERROR)?;
    Ok(sig.as_bytes().to_vec())
}

/// Verifies a DER ECDSA P-256 / SHA-256 signature over `msg`.
fn verify(key: &VerifyingKey, msg: &[u8], sig: &[u8]) -> HsResult<()> {
    let sig = DerSignature::try_from(sig).map_err(|_| ALERT_DECRYPT_ERROR)?;
    key.verify(msg, &sig).map_err(|_| ALERT_DECRYPT_ERROR)
}

/// Finished verify_data over the current transcript.
fn finished_data(master: &[u8; 48], label: &[u8], transcript: &[u8]) -> HsResult<[u8; 12]> {
    let h = sha256(transcript);
    let mut vd = [0u8; 12];
    prf(master, label, &h, &mut vd).ok_or(ALERT_INTERNAL_ERROR)?;
    Ok(vd)
}

impl Dtls {
    /// Creates an endpoint with a fresh self-signed ECDSA P-256 certificate.
    pub fn create() -> Result<Dtls, DtlsError> {
        let c = cert::generate_self_signed_cert().ok_or(DtlsError::CertificateGeneration)?;
        Ok(Dtls {
            cert_der: c.der,
            key: c.key,
            near_digest: c.fingerprint,
            pinned_digest: String::new(),
            started: false,
            as_server: false,
            connected: false,
            failed: false,
            inbound_queue: VecDeque::new(),
            rx_current: Vec::new(),
            rx_off: 0,
            app_pending: Vec::new(),
            app_off: 0,
            tx_queue: VecDeque::new(),
            hs: None,
            rl: RecordLayer::default(),
            now_millis: 0,
        })
    }

    /// SHA-256 fingerprint of the local certificate: 32 upper-case hex pairs joined by colons.
    pub fn fingerprint(&self) -> &str {
        &self.near_digest
    }

    /// DER encoding of the local certificate.
    pub fn certificate_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Starts a handshake as server (passive) or client (active), pinning the peer certificate
    /// to `pinned_digest` (case-insensitive, at most 95 characters are kept).
    pub fn start(&mut self, as_server: bool, pinned_digest: &str) -> Result<(), DtlsError> {
        self.as_server = as_server;
        self.connected = false;
        self.failed = false;
        self.inbound_queue.clear();
        self.rx_current.clear();
        self.rx_off = 0;
        self.app_pending.clear();
        self.app_off = 0;
        self.tx_queue.clear();
        self.rl = RecordLayer::default();
        self.hs = Some(Box::new(Handshake::new()));

        let bytes = pinned_digest.as_bytes();
        let n = bytes.len().min(95);
        let upper: Vec<u8> = bytes[..n].iter().map(u8::to_ascii_uppercase).collect();
        self.pinned_digest = String::from_utf8_lossy(&upper).into_owned();

        self.started = true;
        Ok(())
    }

    /// Feeds one received DTLS datagram. Empty or larger than 2048-byte datagrams are dropped.
    pub fn feed_packet(&mut self, buf: &[u8], now_millis: u64) -> Result<FeedResult, DtlsError> {
        self.now_millis = now_millis;
        if !self.started || self.failed {
            return Err(DtlsError::InvalidState);
        }
        if buf.is_empty() || buf.len() > RX_PKT_MAX {
            return Ok(FeedResult::Pending);
        }
        if self.connected {
            if self.inbound_queue.len() >= RX_QUEUE_CAP {
                self.inbound_queue.pop_front();
            }
            self.inbound_queue.push_back(buf.to_vec());
            return Ok(FeedResult::AppData);
        }
        match self.step_handshake(Some(buf), now_millis)? {
            Some(keys) => Ok(FeedResult::Connected(keys)),
            None => Ok(FeedResult::Pending),
        }
    }

    /// Runs handshake timers: the client sends its first ClientHello, and an expired timer
    /// retransmits the last flight (250 ms doubling to 16 s, then the handshake fails).
    pub fn tick(&mut self, now_millis: u64) -> Result<(), DtlsError> {
        self.now_millis = now_millis;
        if !self.started || self.connected || self.failed {
            return Ok(());
        }
        let Some(mut hs) = self.hs.take() else {
            return Ok(());
        };
        let mut result = Ok(());
        if !self.as_server && hs.state == State::Idle {
            self.client_send_hello(&mut hs, now_millis);
        } else if let Some(deadline) = hs.deadline {
            if now_millis >= deadline {
                if hs.rto_millis >= HS_TIMEOUT_MAX_MILLIS {
                    result = Err(DtlsError::Handshake);
                } else {
                    hs.rto_millis = (hs.rto_millis * 2).min(HS_TIMEOUT_MAX_MILLIS);
                    self.retransmit(&mut hs, now_millis);
                }
            }
        }
        self.hs = Some(hs);
        if result.is_err() {
            self.fail();
        }
        result
    }

    /// Time in milliseconds at which [`Dtls::tick`] next has work to do, if any.
    pub fn next_timeout(&self) -> Option<u64> {
        if !self.started || self.connected || self.failed {
            return None;
        }
        let hs = self.hs.as_ref()?;
        if !self.as_server && hs.state == State::Idle {
            return Some(self.now_millis);
        }
        hs.deadline
    }

    /// True once the handshake completed and the peer fingerprint matched.
    pub fn handshake_done(&self) -> bool {
        self.connected
    }

    /// Queues a close_notify alert to the peer.
    pub fn send_close_notify(&mut self) -> Result<(), DtlsError> {
        if !self.started || !self.connected {
            return Err(DtlsError::InvalidState);
        }
        self.send_alert(ALERT_LEVEL_WARNING, ALERT_CLOSE_NOTIFY);
        Ok(())
    }

    /// Reads decrypted application data (one record, or what fits in `out`); 0 when nothing is
    /// queued.
    pub fn read_app_data(&mut self, out: &mut [u8]) -> Result<usize, DtlsError> {
        if !self.started || !self.connected || self.failed || out.is_empty() {
            return Err(DtlsError::InvalidState);
        }
        loop {
            if self.app_off < self.app_pending.len() {
                let avail = &self.app_pending[self.app_off..];
                let n = out.len().min(avail.len());
                out[..n].copy_from_slice(&avail[..n]);
                self.app_off += n;
                if self.app_off >= self.app_pending.len() {
                    self.app_pending.clear();
                    self.app_off = 0;
                }
                return Ok(n);
            }
            if self.rx_off >= self.rx_current.len() {
                match self.inbound_queue.pop_front() {
                    Some(d) => {
                        self.rx_current = d;
                        self.rx_off = 0;
                    }
                    None => {
                        self.rx_current.clear();
                        self.rx_off = 0;
                        return Ok(0);
                    }
                }
            }
            let dg = std::mem::take(&mut self.rx_current);
            let r = match parse_record(&dg[self.rx_off..]) {
                Some(rec) => {
                    self.rx_off += rec.raw.len();
                    self.app_record(&rec)
                }
                None => {
                    self.rx_off = dg.len();
                    Ok(())
                }
            };
            self.rx_current = dg;
            if let Err(e) = r {
                self.fail();
                return Err(e);
            }
        }
    }

    /// Encrypts `buf` as one application data record and queues it as one datagram.
    pub fn write_app_data(&mut self, buf: &[u8]) -> Result<usize, DtlsError> {
        if !self.started || !self.connected || self.failed || buf.is_empty() {
            return Err(DtlsError::InvalidState);
        }
        if buf.len() > PENDING_TX_MAX || buf.len() > MAX_APP_DATA_LEN {
            return Err(DtlsError::TooLarge);
        }
        let seq = self.rl.upcoming_seqno(1);
        let mut dg = Vec::with_capacity(REC_HDR_LEN + EXPLICIT_NONCE_LEN + buf.len() + GCM_TAG_LEN);
        let sealed = match &self.rl.cipher {
            Some(c) => c.seal(&mut dg, CT_APPLICATION_DATA, 1, seq, buf),
            None => None,
        };
        if sealed.is_none() {
            self.fail();
            return Err(DtlsError::InvalidState);
        }
        self.tx_queue.push_back(dg);
        Ok(buf.len())
    }

    /// Reports whether queued output is flushed; datagrams are queued at once in this sans-IO
    /// design, so a connected session always answers `Ok(true)`.
    pub fn flush_tx(&mut self) -> Result<bool, DtlsError> {
        if !self.started || !self.connected || self.failed {
            return Err(DtlsError::InvalidState);
        }
        Ok(true)
    }

    /// True when post-handshake datagrams wait in the receive queue.
    pub fn has_pending_rx(&self) -> bool {
        !self.inbound_queue.is_empty()
    }

    /// Takes the next datagram to send to the peer.
    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        self.tx_queue.pop_front()
    }

    fn fail(&mut self) {
        self.failed = true;
        self.connected = false;
        if let Some(hs) = self.hs.as_mut() {
            wipe(&mut hs.master);
        }
    }

    fn send_alert(&mut self, level: u8, desc: u8) {
        let mut dg = Vec::new();
        if self.rl.write_epoch == 1 {
            let seq = self.rl.upcoming_seqno(1);
            match &self.rl.cipher {
                Some(c) => {
                    if c.seal(&mut dg, CT_ALERT, 1, seq, &[level, desc]).is_none() {
                        return;
                    }
                }
                None => return,
            }
        } else {
            let seq = self.rl.upcoming_seqno(0);
            record::write_plain(&mut dg, CT_ALERT, seq, &[level, desc]);
        }
        self.tx_queue.push_back(dg);
    }

    /// Advances the handshake with an optional datagram; returns the SRTP keys on completion.
    fn step_handshake(
        &mut self,
        dg: Option<&[u8]>,
        now: u64,
    ) -> Result<Option<SrtpKeys>, DtlsError> {
        let Some(mut hs) = self.hs.take() else {
            return Err(DtlsError::InvalidState);
        };
        let r = self.drive(&mut hs, dg, now);
        self.hs = Some(hs);
        match r {
            Ok(false) => Ok(None),
            Ok(true) => match self.finish_handshake() {
                Ok(keys) => Ok(Some(keys)),
                Err(e) => {
                    self.fail();
                    Err(e)
                }
            },
            Err(alert) => {
                if alert != NO_ALERT {
                    self.send_alert(ALERT_LEVEL_FATAL, alert);
                }
                self.fail();
                Err(DtlsError::Handshake)
            }
        }
    }

    fn drive(&mut self, hs: &mut Handshake, dg: Option<&[u8]>, now: u64) -> HsResult<bool> {
        if !self.as_server && hs.state == State::Idle {
            self.client_send_hello(hs, now);
        }
        if let Some(dg) = dg {
            let mut off = 0usize;
            while off < dg.len() {
                let Some(rec) = parse_record(&dg[off..]) else {
                    break;
                };
                off += rec.raw.len();
                self.handshake_record(hs, &rec, now)?;
                self.advance(hs, now)?;
                if hs.state == State::Done {
                    self.rx_current = dg[off..].to_vec();
                    self.rx_off = 0;
                    return Ok(true);
                }
            }
        }
        Ok(hs.state == State::Done)
    }

    /// Verifies the peer, exports the SRTP keys, and marks the session connected.
    fn finish_handshake(&mut self) -> Result<SrtpKeys, DtlsError> {
        let Some(hs) = self.hs.as_mut() else {
            return Err(DtlsError::InvalidState);
        };
        let Some(far_certificate) = hs.far_certificate.as_ref() else {
            return Err(DtlsError::NoPeerCertificate);
        };
        let seen_digest = cert::sha256_digest_text(far_certificate);
        if self.pinned_digest.is_empty() || seen_digest != self.pinned_digest {
            return Err(DtlsError::FingerprintMismatch);
        }
        if hs.srtp_profile != SRTP_AES128_CM_HMAC_SHA1_80 {
            return Err(DtlsError::SrtpProfile);
        }

        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&hs.client_nonce);
        seed[32..].copy_from_slice(&hs.server_nonce);
        let mut key_block = [0u8; 60];
        let ok = prf(&hs.master, b"EXTRACTOR-dtls_srtp", &seed, &mut key_block);
        wipe(&mut hs.master);
        if ok.is_none() {
            wipe(&mut key_block);
            return Err(DtlsError::Exporter);
        }

        let mut keys = SrtpKeys {
            profile: SRTP_AES128_CM_HMAC_SHA1_80,
            near_key: [0; 32],
            near_key_len: 30,
            far_key: [0; 32],
            far_key_len: 30,
        };
        // key_block = client_key(16) | server_key(16) | client_salt(14) | server_salt(14)
        let (near_key, local_salt, far_key, remote_salt) = if self.as_server {
            (16..32, 46..60, 0..16, 32..46)
        } else {
            (0..16, 32..46, 16..32, 46..60)
        };
        keys.near_key[..16].copy_from_slice(&key_block[near_key]);
        keys.near_key[16..30].copy_from_slice(&key_block[local_salt]);
        keys.far_key[..16].copy_from_slice(&key_block[far_key]);
        keys.far_key[16..30].copy_from_slice(&key_block[remote_salt]);
        wipe(&mut key_block);

        if !self.as_server {
            self.hs = None;
        }
        self.connected = true;
        Ok(keys)
    }

    /// Handles one record received while the handshake runs.
    fn handshake_record(&mut self, hs: &mut Handshake, rec: &Record<'_>, now: u64) -> HsResult<()> {
        if self.as_server && hs.state == State::Idle && hs.partial.is_empty() {
            // The first record of an initial handshake must be an epoch 0 ClientHello record.
            if rec.ctype != CT_HANDSHAKE || rec.epoch != 0 {
                return Err(NO_ALERT);
            }
        }
        if rec.epoch != self.rl.read_epoch {
            if rec.epoch == self.rl.read_epoch + 1 && hs.future.len() < MAX_FUTURE_RECORDS {
                hs.future.push(rec.raw.to_vec());
            }
            return Ok(());
        }
        let e = usize::from(rec.epoch.min(1));
        if !self.rl.replay[e].check(rec.seq) {
            return Ok(());
        }
        let plain = if rec.epoch == 0 {
            rec.body.to_vec()
        } else {
            match self.rl.cipher.as_ref().and_then(|c| c.open(rec)) {
                Some(p) => p,
                None => return Ok(()),
            }
        };
        self.rl.replay[e].update(rec.seq);
        match rec.ctype {
            CT_HANDSHAKE => self.handshake_fragments(hs, &plain, rec.epoch, rec.seq, now),
            CT_CHANGE_CIPHER_SPEC => {
                if plain == [1] {
                    hs.ccs_received = true;
                }
                Ok(())
            }
            CT_ALERT => {
                if plain.len() >= 2
                    && (plain[0] == ALERT_LEVEL_FATAL || plain[1] == ALERT_CLOSE_NOTIFY)
                {
                    return Err(NO_ALERT);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Splits a handshake record into fragments and buffers them.
    fn handshake_fragments(
        &mut self,
        hs: &mut Handshake,
        plain: &[u8],
        epoch: u16,
        record_seqno: u64,
        now: u64,
    ) -> HsResult<()> {
        let mut p = 0usize;
        while plain.len() - p >= HS_HDR_LEN {
            let h = &plain[p..];
            let handshake_kind = h[0];
            let total = get_u24(&h[1..4]);
            let seq = u16::from_be_bytes([h[4], h[5]]);
            let fragment_at = get_u24(&h[6..9]);
            let fragment_len = get_u24(&h[9..12]);
            if HS_HDR_LEN + fragment_len > h.len() {
                break;
            }
            let frag = &h[HS_HDR_LEN..HS_HDR_LEN + fragment_len];
            p += HS_HDR_LEN + fragment_len;
            self.handshake_fragment(
                hs,
                handshake_kind,
                total,
                seq,
                fragment_at,
                frag,
                epoch,
                record_seqno,
                now,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handshake_fragment(
        &mut self,
        hs: &mut Handshake,
        handshake_kind: u8,
        total: usize,
        seq: u16,
        fragment_at: usize,
        frag: &[u8],
        epoch: u16,
        record_seqno: u64,
        now: u64,
    ) -> HsResult<()> {
        let fragmented = fragment_at != 0 || frag.len() != total;
        if self.as_server && hs.state == State::Idle {
            if handshake_kind != HT_CLIENT_HELLO {
                return Err(NO_ALERT);
            }
            if fragmented && (total == 0 || total > CH_REASM_MAX) {
                return Ok(());
            }
            let restart = match hs.partial.get(&seq) {
                Some(p) => p.total != total || hs.recv_seq != seq,
                None => true,
            };
            if restart {
                hs.partial.clear();
                hs.recv_seq = seq;
                hs.ch_min_rec_seq = record_seqno;
            } else if record_seqno < hs.ch_min_rec_seq {
                hs.ch_min_rec_seq = record_seqno;
            }
        } else {
            if seq < hs.recv_seq {
                if Some(seq) == hs.prev_flight_last
                    && handshake_kind != HT_HELLO_VERIFY_REQUEST
                    && !hs.flight.is_empty()
                {
                    self.retransmit(hs, now);
                }
                return Ok(());
            }
            if total > HS_MSG_MAX || seq - hs.recv_seq >= MAX_FUTURE_MESSAGES {
                return Ok(());
            }
        }
        if fragment_at > total || frag.len() > total - fragment_at {
            return Ok(());
        }
        let entry = hs
            .partial
            .entry(seq)
            .or_insert_with(|| Partial::new(handshake_kind, total, epoch));
        if entry.handshake_kind != handshake_kind || entry.total != total {
            return Ok(());
        }
        entry.add(fragment_at, frag);
        entry.epoch = epoch;
        Ok(())
    }

    /// Processes buffered messages in sequence order and the switch to epoch 1.
    fn advance(&mut self, hs: &mut Handshake, now: u64) -> HsResult<()> {
        loop {
            if hs.state == State::Done {
                return Ok(());
            }
            let ready = hs.partial.get(&hs.recv_seq).is_some_and(Partial::complete);
            if ready {
                let seq = hs.recv_seq;
                let Some(msg) = hs.partial.remove(&seq) else {
                    return Ok(());
                };
                hs.recv_seq = hs.recv_seq.wrapping_add(1);
                self.handle_message(hs, msg.handshake_kind, seq, &msg.body, msg.epoch, now)?;
                continue;
            }
            if hs.state == State::WaitCcs && hs.ccs_received {
                hs.state = State::WaitFinished;
                self.rl.read_epoch = 1;
                let future = std::mem::take(&mut hs.future);
                for raw in &future {
                    if let Some(rec) = parse_record(raw) {
                        self.handshake_record(hs, &rec, now)?;
                    }
                }
                continue;
            }
            return Ok(());
        }
    }

    fn handle_message(
        &mut self,
        hs: &mut Handshake,
        handshake_kind: u8,
        seq: u16,
        body: &[u8],
        epoch: u16,
        now: u64,
    ) -> HsResult<()> {
        match (hs.state, handshake_kind) {
            (State::Idle, HT_CLIENT_HELLO) if self.as_server => {
                self.server_client_hello(hs, seq, body, now)
            }
            (State::WaitServerHello, HT_HELLO_VERIFY_REQUEST) => {
                self.client_hello_verify_request(hs, seq, body, now)
            }
            (State::WaitServerHello, HT_SERVER_HELLO) => client_server_hello(hs, seq, body),
            (State::WaitServerCert, HT_CERTIFICATE) => {
                let leaf = parse_certificate_list(body)?.ok_or(ALERT_DECODE_ERROR)?;
                let key = cert::peer_public_key(&leaf).ok_or(ALERT_BAD_CERTIFICATE)?;
                hs.far_certificate = Some(leaf);
                hs.far_public_key = Some(key);
                hs.append(handshake_kind, seq, body);
                hs.state = State::WaitServerKeyExchange;
                Ok(())
            }
            (State::WaitServerKeyExchange, HT_SERVER_KEY_EXCHANGE) => {
                client_server_key_exchange(hs, seq, body)
            }
            (State::WaitCertReqOrDone, HT_CERTIFICATE_REQUEST) => {
                let mut r = Reader::new(body);
                r.vec8()?;
                let algs = r.vec16()?;
                if algs.len() % 2 != 0 {
                    return Err(ALERT_DECODE_ERROR);
                }
                r.vec16()?;
                r.end()?;
                hs.cert_requested = true;
                hs.append(handshake_kind, seq, body);
                hs.state = State::WaitServerHelloDone;
                Ok(())
            }
            (State::WaitCertReqOrDone | State::WaitServerHelloDone, HT_SERVER_HELLO_DONE) => {
                self.client_server_hello_done(hs, seq, body, now)
            }
            (State::WaitClientCert, HT_CERTIFICATE) => {
                if let Some(leaf) = parse_certificate_list(body)? {
                    let key = cert::peer_public_key(&leaf).ok_or(ALERT_BAD_CERTIFICATE)?;
                    hs.far_certificate = Some(leaf);
                    hs.far_public_key = Some(key);
                }
                hs.append(handshake_kind, seq, body);
                hs.state = State::WaitClientKeyExchange;
                Ok(())
            }
            (State::WaitClientKeyExchange, HT_CLIENT_KEY_EXCHANGE) => {
                self.server_client_key_exchange(hs, seq, body)
            }
            (State::WaitCertVerify, HT_CERTIFICATE_VERIFY) => {
                let mut r = Reader::new(body);
                if r.u16()? != SIG_ECDSA_SECP256R1_SHA256 {
                    return Err(ALERT_ILLEGAL_PARAMETER);
                }
                let sig = r.vec16()?;
                r.end()?;
                let key = hs.far_public_key.as_ref().ok_or(ALERT_INTERNAL_ERROR)?;
                verify(key, &hs.transcript, sig)?;
                hs.append(handshake_kind, seq, body);
                hs.state = State::WaitCcs;
                Ok(())
            }
            (State::WaitFinished, HT_FINISHED) if epoch == 1 => {
                if self.as_server {
                    self.server_finished(hs, seq, body, now)
                } else {
                    let expected = finished_data(&hs.master, b"server finished", &hs.transcript)?;
                    if !ct_eq(body, &expected) {
                        return Err(ALERT_DECRYPT_ERROR);
                    }
                    hs.append(handshake_kind, seq, body);
                    hs.peer_flight_done(seq);
                    hs.flight.clear();
                    hs.state = State::Done;
                    Ok(())
                }
            }
            _ => Err(ALERT_UNEXPECTED_MESSAGE),
        }
    }

    /// Sends the current flight again and re-arms its timer (not for the final flight).
    fn retransmit(&mut self, hs: &mut Handshake, now: u64) {
        transmit(&hs.flight, &mut self.rl, &mut self.tx_queue);
        if hs.deadline.is_some() {
            hs.deadline = Some(now + hs.rto_millis);
        }
    }

    /// Sends a new flight; the final flight of the handshake gets no retransmission timer.
    fn start_flight(&mut self, hs: &mut Handshake, now: u64, final_flight: bool) {
        transmit(&hs.flight, &mut self.rl, &mut self.tx_queue);
        hs.deadline = if final_flight {
            None
        } else {
            Some(now + hs.rto_millis)
        };
    }

    // ---- client side ----

    fn client_send_hello(&mut self, hs: &mut Handshake, now: u64) {
        if hs.state == State::Idle {
            random_bytes(&mut hs.client_nonce);
        }
        let mut b = Vec::with_capacity(128);
        b.extend_from_slice(&DTLS12);
        b.extend_from_slice(&hs.client_nonce);
        b.push(0);
        b.push(hs.cookie.len() as u8);
        b.extend_from_slice(&hs.cookie);
        push_u16(&mut b, 4);
        push_u16(&mut b, SUITE_ECDHE_ECDSA_AES128_GCM_SHA256);
        push_u16(&mut b, SUITE_EMPTY_RENEGOTIATION_INFO_SCSV);
        b.extend_from_slice(&[1, 0]);

        let mut ext = Vec::with_capacity(48);
        push_u16(&mut ext, EXT_USE_SRTP);
        ext.extend_from_slice(&[0x00, 0x05, 0x00, 0x02]);
        push_u16(&mut ext, SRTP_AES128_CM_HMAC_SHA1_80);
        ext.push(0);
        push_u16(&mut ext, EXT_SUPPORTED_GROUPS);
        ext.extend_from_slice(&[0x00, 0x04, 0x00, 0x02]);
        push_u16(&mut ext, GROUP_SECP256R1);
        push_u16(&mut ext, EXT_SIGNATURE_ALGORITHMS);
        ext.extend_from_slice(&[0x00, 0x04, 0x00, 0x02]);
        push_u16(&mut ext, SIG_ECDSA_SECP256R1_SHA256);
        push_u16(&mut ext, EXT_EC_POINT_FORMATS);
        ext.extend_from_slice(&[0x00, 0x02, 0x01, 0x00]);
        push_u16(&mut ext, EXT_EXTENDED_MASTER_SECRET);
        ext.extend_from_slice(&[0x00, 0x00]);
        push_u16(&mut b, ext.len() as u16);
        b.extend_from_slice(&ext);

        let seq = hs.next_send_seq();
        let msg = hs_msg(HT_CLIENT_HELLO, seq, &b);
        hs.transcript.extend_from_slice(&msg);
        hs.flight = vec![FlightMsg::Handshake { epoch: 0, msg }];
        hs.state = State::WaitServerHello;
        self.start_flight(hs, now, false);
    }

    fn client_hello_verify_request(
        &mut self,
        hs: &mut Handshake,
        seq: u16,
        body: &[u8],
        now: u64,
    ) -> HsResult<()> {
        let mut r = Reader::new(body);
        let version = r.u16()?;
        if version != 0xFEFD && version != 0xFEFF {
            return Err(ALERT_PROTOCOL_VERSION);
        }
        let cookie = r.vec8()?;
        hs.cookie = cookie.to_vec();
        hs.transcript.clear();
        hs.peer_flight_done(seq);
        self.client_send_hello(hs, now);
        Ok(())
    }

    fn client_server_hello_done(
        &mut self,
        hs: &mut Handshake,
        seq: u16,
        body: &[u8],
        now: u64,
    ) -> HsResult<()> {
        if !body.is_empty() {
            return Err(ALERT_DECODE_ERROR);
        }
        hs.append(HT_SERVER_HELLO_DONE, seq, body);
        hs.peer_flight_done(seq);

        let mut flight = Vec::with_capacity(5);
        if hs.cert_requested {
            let s = hs.next_send_seq();
            let msg = hs_msg(HT_CERTIFICATE, s, &certificate_body(&self.cert_der));
            hs.transcript.extend_from_slice(&msg);
            flight.push(FlightMsg::Handshake { epoch: 0, msg });
        }

        let peer = hs.peer_ecdh.ok_or(ALERT_INTERNAL_ERROR)?;
        let eph = generate_ephemeral()?;
        let point = encode_point(&eph.public_key());
        let mut cke = Vec::with_capacity(66);
        cke.push(point.len() as u8);
        cke.extend_from_slice(&point);
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_CLIENT_KEY_EXCHANGE, s, &cke);
        hs.transcript.extend_from_slice(&msg);
        flight.push(FlightMsg::Handshake { epoch: 0, msg });

        let shared = eph.diffie_hellman(&peer);
        derive_master(hs, shared.raw_secret_bytes().as_slice())?;
        self.install_keys(hs, true)?;

        if hs.cert_requested {
            let sig = sign(&self.key, &hs.transcript)?;
            let mut cv = Vec::with_capacity(sig.len() + 4);
            push_u16(&mut cv, SIG_ECDSA_SECP256R1_SHA256);
            push_u16(&mut cv, sig.len() as u16);
            cv.extend_from_slice(&sig);
            let s = hs.next_send_seq();
            let msg = hs_msg(HT_CERTIFICATE_VERIFY, s, &cv);
            hs.transcript.extend_from_slice(&msg);
            flight.push(FlightMsg::Handshake { epoch: 0, msg });
        }

        flight.push(FlightMsg::Ccs);
        let vd = finished_data(&hs.master, b"client finished", &hs.transcript)?;
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_FINISHED, s, &vd);
        hs.transcript.extend_from_slice(&msg);
        flight.push(FlightMsg::Handshake { epoch: 1, msg });

        hs.flight = flight;
        hs.state = State::WaitCcs;
        self.start_flight(hs, now, false);
        Ok(())
    }

    // ---- server side ----

    fn server_client_hello(
        &mut self,
        hs: &mut Handshake,
        seq: u16,
        body: &[u8],
        now: u64,
    ) -> HsResult<()> {
        let ch = parse_client_hello(body)?;
        hs.client_nonce = ch.random;
        hs.ems = ch.ems;
        hs.srtp_profile = ch.srtp_profile;
        hs.append(HT_CLIENT_HELLO, seq, body);
        hs.send_seq = seq;
        self.rl.write_seq[0] = hs.ch_min_rec_seq;
        hs.peer_flight_done(seq);

        let mut flight = Vec::with_capacity(5);

        // ServerHello
        random_bytes(&mut hs.server_nonce);
        let mut session_token = [0u8; 32];
        random_bytes(&mut session_token);
        let mut sh = Vec::with_capacity(96);
        sh.extend_from_slice(&DTLS12);
        sh.extend_from_slice(&hs.server_nonce);
        sh.push(32);
        sh.extend_from_slice(&session_token);
        push_u16(&mut sh, SUITE_ECDHE_ECDSA_AES128_GCM_SHA256);
        sh.push(0);
        let mut ext = Vec::new();
        if ch.secure_renegotiation {
            push_u16(&mut ext, EXT_RENEGOTIATION_INFO);
            ext.extend_from_slice(&[0x00, 0x01, 0x00]);
        }
        if ch.ems {
            push_u16(&mut ext, EXT_EXTENDED_MASTER_SECRET);
            ext.extend_from_slice(&[0x00, 0x00]);
        }
        if ch.point_formats {
            push_u16(&mut ext, EXT_EC_POINT_FORMATS);
            ext.extend_from_slice(&[0x00, 0x02, 0x01, 0x00]);
        }
        if ch.srtp_profile == SRTP_AES128_CM_HMAC_SHA1_80 {
            push_u16(&mut ext, EXT_USE_SRTP);
            ext.extend_from_slice(&[0x00, 0x05, 0x00, 0x02]);
            push_u16(&mut ext, SRTP_AES128_CM_HMAC_SHA1_80);
            ext.push(0);
        }
        if !ext.is_empty() {
            push_u16(&mut sh, ext.len() as u16);
            sh.extend_from_slice(&ext);
        }
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_SERVER_HELLO, s, &sh);
        hs.transcript.extend_from_slice(&msg);
        flight.push(FlightMsg::Handshake { epoch: 0, msg });

        // Certificate
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_CERTIFICATE, s, &certificate_body(&self.cert_der));
        hs.transcript.extend_from_slice(&msg);
        flight.push(FlightMsg::Handshake { epoch: 0, msg });

        // ServerKeyExchange
        let eph = generate_ephemeral()?;
        let point = encode_point(&eph.public_key());
        let mut ske = Vec::with_capacity(160);
        ske.push(3);
        push_u16(&mut ske, GROUP_SECP256R1);
        ske.push(point.len() as u8);
        ske.extend_from_slice(&point);
        let mut signed = Vec::with_capacity(64 + ske.len());
        signed.extend_from_slice(&hs.client_nonce);
        signed.extend_from_slice(&hs.server_nonce);
        signed.extend_from_slice(&ske);
        let sig = sign(&self.key, &signed)?;
        push_u16(&mut ske, SIG_ECDSA_SECP256R1_SHA256);
        push_u16(&mut ske, sig.len() as u16);
        ske.extend_from_slice(&sig);
        hs.ecdh = Some(eph);
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_SERVER_KEY_EXCHANGE, s, &ske);
        hs.transcript.extend_from_slice(&msg);
        flight.push(FlightMsg::Handshake { epoch: 0, msg });

        // CertificateRequest: ecdsa_sign, ecdsa_secp256r1_sha256, no CA names
        let mut cr = vec![1, CERT_TYPE_ECDSA_SIGN];
        push_u16(&mut cr, 2);
        push_u16(&mut cr, SIG_ECDSA_SECP256R1_SHA256);
        push_u16(&mut cr, 0);
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_CERTIFICATE_REQUEST, s, &cr);
        hs.transcript.extend_from_slice(&msg);
        flight.push(FlightMsg::Handshake { epoch: 0, msg });

        // ServerHelloDone
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_SERVER_HELLO_DONE, s, &[]);
        hs.transcript.extend_from_slice(&msg);
        flight.push(FlightMsg::Handshake { epoch: 0, msg });

        hs.flight = flight;
        hs.state = State::WaitClientCert;
        self.start_flight(hs, now, false);
        Ok(())
    }

    fn server_client_key_exchange(
        &mut self,
        hs: &mut Handshake,
        seq: u16,
        body: &[u8],
    ) -> HsResult<()> {
        let mut r = Reader::new(body);
        let point = r.vec8()?;
        r.end()?;
        let peer = decode_point(point)?;
        hs.append(HT_CLIENT_KEY_EXCHANGE, seq, body);
        let eph = hs.ecdh.take().ok_or(ALERT_INTERNAL_ERROR)?;
        let shared = eph.diffie_hellman(&peer);
        derive_master(hs, shared.raw_secret_bytes().as_slice())?;
        self.install_keys(hs, false)?;
        hs.state = if hs.far_public_key.is_some() {
            State::WaitCertVerify
        } else {
            State::WaitCcs
        };
        Ok(())
    }

    fn server_finished(
        &mut self,
        hs: &mut Handshake,
        seq: u16,
        body: &[u8],
        now: u64,
    ) -> HsResult<()> {
        let expected = finished_data(&hs.master, b"client finished", &hs.transcript)?;
        if !ct_eq(body, &expected) {
            return Err(ALERT_DECRYPT_ERROR);
        }
        hs.append(HT_FINISHED, seq, body);
        hs.peer_flight_done(seq);
        let vd = finished_data(&hs.master, b"server finished", &hs.transcript)?;
        let s = hs.next_send_seq();
        let msg = hs_msg(HT_FINISHED, s, &vd);
        hs.transcript.extend_from_slice(&msg);
        hs.flight = vec![FlightMsg::Ccs, FlightMsg::Handshake { epoch: 1, msg }];
        hs.state = State::Done;
        self.start_flight(hs, now, true);
        Ok(())
    }

    /// Derives the key block from the master secret and installs the epoch 1 cipher.
    fn install_keys(&mut self, hs: &Handshake, is_client: bool) -> HsResult<()> {
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&hs.server_nonce);
        seed[32..].copy_from_slice(&hs.client_nonce);
        let mut kb = [0u8; 40];
        prf(&hs.master, b"key expansion", &seed, &mut kb).ok_or(ALERT_INTERNAL_ERROR)?;
        let c = Cipher::from_key_block(&kb, is_client);
        wipe(&mut kb);
        self.rl.cipher = Some(c.ok_or(ALERT_INTERNAL_ERROR)?);
        Ok(())
    }

    /// Handles one record after the handshake.
    fn app_record(&mut self, rec: &Record<'_>) -> Result<(), DtlsError> {
        if rec.epoch != self.rl.read_epoch || rec.epoch != 1 {
            return Ok(());
        }
        if !self.rl.replay[1].check(rec.seq) {
            return Ok(());
        }
        let Some(plain) = self.rl.cipher.as_ref().and_then(|c| c.open(rec)) else {
            return Ok(());
        };
        self.rl.replay[1].update(rec.seq);
        match rec.ctype {
            CT_APPLICATION_DATA => {
                // Application data from the peer proves it got the final flight.
                self.hs = None;
                if !plain.is_empty() {
                    self.app_pending = plain;
                    self.app_off = 0;
                }
                Ok(())
            }
            CT_ALERT => {
                if plain.len() >= 2 {
                    if plain[0] == ALERT_LEVEL_FATAL {
                        return Err(DtlsError::Read);
                    }
                    if plain[1] == ALERT_CLOSE_NOTIFY {
                        return Err(DtlsError::PeerClosed);
                    }
                }
                Ok(())
            }
            CT_HANDSHAKE => {
                if plain.len() >= HS_HDR_LEN {
                    let seq = u16::from_be_bytes([plain[4], plain[5]]);
                    if let Some(mut hs) = self.hs.take() {
                        if Some(seq) == hs.prev_flight_last
                            && plain[0] != HT_HELLO_VERIFY_REQUEST
                            && !hs.flight.is_empty()
                        {
                            let now = self.now_millis;
                            self.retransmit(&mut hs, now);
                        }
                        self.hs = Some(hs);
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl Drop for Dtls {
    fn drop(&mut self) {
        self.hs = None;
        self.rl.cipher = None;
        wipe(&mut self.app_pending);
    }
}

/// Computes the master secret, extended (RFC 7627) when negotiated.
fn derive_master(hs: &mut Handshake, pms: &[u8]) -> HsResult<()> {
    if hs.ems {
        let session_hash = sha256(&hs.transcript);
        prf(
            pms,
            b"extended master secret",
            &session_hash,
            &mut hs.master,
        )
        .ok_or(ALERT_INTERNAL_ERROR)
    } else {
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&hs.client_nonce);
        seed[32..].copy_from_slice(&hs.server_nonce);
        prf(pms, b"master secret", &seed, &mut hs.master).ok_or(ALERT_INTERNAL_ERROR)
    }
}

fn client_server_hello(hs: &mut Handshake, seq: u16, body: &[u8]) -> HsResult<()> {
    let mut r = Reader::new(body);
    if r.u16()? != 0xFEFD {
        return Err(ALERT_PROTOCOL_VERSION);
    }
    hs.server_nonce.copy_from_slice(r.take(32)?);
    let sid = r.vec8()?;
    if sid.len() > 32 {
        return Err(ALERT_DECODE_ERROR);
    }
    if r.u16()? != SUITE_ECDHE_ECDSA_AES128_GCM_SHA256 {
        return Err(ALERT_ILLEGAL_PARAMETER);
    }
    if r.u8()? != 0 {
        return Err(ALERT_ILLEGAL_PARAMETER);
    }
    if r.remaining() > 0 {
        let exts = r.vec16()?;
        r.end()?;
        let mut er = Reader::new(exts);
        while er.remaining() > 0 {
            let id = er.u16()?;
            let data = er.vec16()?;
            match id {
                EXT_RENEGOTIATION_INFO => {
                    if data != [0] {
                        return Err(ALERT_HANDSHAKE_FAILURE);
                    }
                }
                EXT_EXTENDED_MASTER_SECRET => {
                    if !data.is_empty() {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    hs.ems = true;
                }
                EXT_USE_SRTP => {
                    if data.len() < 5 || data.len() != usize::from(data[4]) + 5 {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    if data[0] != 0 || data[1] != 2 {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    let profile = u16::from_be_bytes([data[2], data[3]]);
                    if profile != SRTP_AES128_CM_HMAC_SHA1_80 {
                        return Err(ALERT_HANDSHAKE_FAILURE);
                    }
                    if data.len() > 5 {
                        return Err(ALERT_ILLEGAL_PARAMETER);
                    }
                    hs.srtp_profile = profile;
                }
                _ => {}
            }
        }
    }
    hs.append(HT_SERVER_HELLO, seq, body);
    hs.state = State::WaitServerCert;
    Ok(())
}

fn client_server_key_exchange(hs: &mut Handshake, seq: u16, body: &[u8]) -> HsResult<()> {
    let mut r = Reader::new(body);
    if r.u8()? != 3 {
        return Err(ALERT_ILLEGAL_PARAMETER);
    }
    if r.u16()? != GROUP_SECP256R1 {
        return Err(ALERT_HANDSHAKE_FAILURE);
    }
    let point = r.vec8()?;
    let peer = decode_point(point)?;
    let params = &body[..4 + point.len()];
    if r.u16()? != SIG_ECDSA_SECP256R1_SHA256 {
        return Err(ALERT_ILLEGAL_PARAMETER);
    }
    let sig = r.vec16()?;
    r.end()?;
    let mut signed = Vec::with_capacity(64 + params.len());
    signed.extend_from_slice(&hs.client_nonce);
    signed.extend_from_slice(&hs.server_nonce);
    signed.extend_from_slice(params);
    let key = hs.far_public_key.as_ref().ok_or(ALERT_INTERNAL_ERROR)?;
    verify(key, &signed, sig)?;
    hs.peer_ecdh = Some(peer);
    hs.append(HT_SERVER_KEY_EXCHANGE, seq, body);
    hs.state = State::WaitCertReqOrDone;
    Ok(())
}

/// What the server keeps from a ClientHello.
struct ClientHello {
    random: [u8; 32],
    ems: bool,
    secure_renegotiation: bool,
    point_formats: bool,
    srtp_profile: u16,
}

/// Parses a ClientHello and checks it against the supported version, cipher suite, curve,
/// signature algorithm and SRTP profile.
fn parse_client_hello(body: &[u8]) -> HsResult<ClientHello> {
    if body.len() < 38 {
        return Err(ALERT_DECODE_ERROR);
    }
    let mut r = Reader::new(body);
    if r.u16()? != 0xFEFD {
        return Err(ALERT_PROTOCOL_VERSION);
    }
    let mut random = [0u8; 32];
    random.copy_from_slice(r.take(32)?);
    let sid = r.vec8()?;
    if sid.len() > 32 {
        return Err(ALERT_DECODE_ERROR);
    }
    let cookie = r.vec8()?;
    if !cookie.is_empty() {
        // No cookie was ever sent, so a non-empty one is a probe: fail without an alert.
        return Err(NO_ALERT);
    }
    let suites = r.vec16()?;
    if suites.len() < 2 || suites.len() % 2 != 0 {
        return Err(ALERT_DECODE_ERROR);
    }
    let comp = r.vec8()?;
    if comp.is_empty() || comp.len() > 16 {
        return Err(ALERT_DECODE_ERROR);
    }

    let mut ch = ClientHello {
        random,
        ems: false,
        secure_renegotiation: false,
        point_formats: false,
        srtp_profile: 0,
    };
    let mut groups: Option<Vec<u16>> = None;
    let mut sig_algs_ok = false;

    if r.remaining() > 0 {
        let exts = r.vec16()?;
        r.end()?;
        let mut er = Reader::new(exts);
        while er.remaining() > 0 {
            let id = er.u16()?;
            let data = er.vec16()?;
            match id {
                EXT_RENEGOTIATION_INFO => {
                    if data != [0] {
                        return Err(ALERT_HANDSHAKE_FAILURE);
                    }
                    ch.secure_renegotiation = true;
                }
                EXT_SIGNATURE_ALGORITHMS => {
                    let mut dr = Reader::new(data);
                    let list = dr.vec16()?;
                    dr.end()?;
                    if list.len() % 2 != 0 {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    sig_algs_ok =
                        list.as_chunks::<2>().0.iter().any(|c| {
                            u16::from_be_bytes([c[0], c[1]]) == SIG_ECDSA_SECP256R1_SHA256
                        });
                    if !sig_algs_ok {
                        return Err(ALERT_HANDSHAKE_FAILURE);
                    }
                }
                EXT_SUPPORTED_GROUPS => {
                    let mut dr = Reader::new(data);
                    let list = dr.vec16()?;
                    dr.end()?;
                    if list.len() % 2 != 0 {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    if groups.is_some() {
                        return Err(ALERT_ILLEGAL_PARAMETER);
                    }
                    groups = Some(
                        list.as_chunks::<2>()
                            .0
                            .iter()
                            .map(|c| u16::from_be_bytes([c[0], c[1]]))
                            .filter(|g| *g == GROUP_SECP256R1)
                            .collect(),
                    );
                }
                EXT_EC_POINT_FORMATS => {
                    if data.is_empty() || usize::from(data[0]) + 1 != data.len() {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    ch.point_formats = true;
                }
                EXT_EXTENDED_MASTER_SECRET => {
                    if !data.is_empty() {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    ch.ems = true;
                }
                EXT_USE_SRTP => {
                    if data.len() < 3 {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    let plen = usize::from(u16::from_be_bytes([data[0], data[1]]));
                    if plen > data.len() - 3 || plen % 2 != 0 {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    let offered =
                        data[2..2 + plen].as_chunks::<2>().0.iter().any(|c| {
                            u16::from_be_bytes([c[0], c[1]]) == SRTP_AES128_CM_HMAC_SHA1_80
                        });
                    let mki_len = usize::from(data[2 + plen]);
                    if mki_len + plen + 3 != data.len() {
                        return Err(ALERT_DECODE_ERROR);
                    }
                    ch.srtp_profile = if offered {
                        SRTP_AES128_CM_HMAC_SHA1_80
                    } else {
                        0
                    };
                }
                _ => {}
            }
        }
    }

    let mut suite_offered = false;
    for c in suites.as_chunks::<2>().0 {
        match u16::from_be_bytes([c[0], c[1]]) {
            SUITE_EMPTY_RENEGOTIATION_INFO_SCSV => ch.secure_renegotiation = true,
            SUITE_ECDHE_ECDSA_AES128_GCM_SHA256 => suite_offered = true,
            _ => {}
        }
    }
    let has_curve = groups.as_ref().is_some_and(|g| !g.is_empty());
    if !suite_offered || !has_curve || !sig_algs_ok {
        return Err(ALERT_HANDSHAKE_FAILURE);
    }
    Ok(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_app_data_len_matches_record_overhead() {
        assert_eq!(MAX_APP_DATA_LEN, 1163);
    }

    #[test]
    fn hs_msg_layout() {
        let m = hs_msg(HT_FINISHED, 0x0102, &[9, 8, 7]);
        assert_eq!(m, vec![20, 0, 0, 3, 1, 2, 0, 0, 0, 0, 0, 3, 9, 8, 7]);
    }

    #[test]
    fn client_hello_without_p256_is_rejected() {
        let mut b = Vec::new();
        b.extend_from_slice(&DTLS12);
        b.extend_from_slice(&[0u8; 32]);
        b.push(0);
        b.push(0);
        b.extend_from_slice(&[0, 2, 0xC0, 0x2B, 1, 0]);
        let ext = [0x00, 0x0A, 0x00, 0x04, 0x00, 0x02, 0x00, 0x1D];
        push_u16(&mut b, ext.len() as u16);
        b.extend_from_slice(&ext);
        assert_eq!(parse_client_hello(&b).err(), Some(ALERT_HANDSHAKE_FAILURE));
    }

    #[test]
    fn client_hello_with_cookie_fails_without_alert() {
        let mut b = Vec::new();
        b.extend_from_slice(&DTLS12);
        b.extend_from_slice(&[0u8; 32]);
        b.push(0);
        b.extend_from_slice(&[2, 0xAA, 0xBB]);
        b.extend_from_slice(&[0, 2, 0xC0, 0x2B, 1, 0]);
        assert_eq!(parse_client_hello(&b).err(), Some(NO_ALERT));
    }
}
