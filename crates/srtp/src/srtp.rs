//! RFC 3711 SRTP / SRTCP for the AES_CM_128_HMAC_SHA1_80 profile.
//!
//! Packets are processed in place on the caller's buffer; nothing is allocated per packet.

use std::sync::{Mutex, MutexGuard, PoisonError};

use aes::cipher::KeyInit;
use aes::Aes128;
use ctr::cipher::{InnerIvInit, StreamCipher, StreamCipherCoreWrapper};
use hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::crypto::zeroize;

/// DTLS-SRTP protection profile id of AES_CM_128_HMAC_SHA1_80 (RFC 5764).
pub const SRTP_AES128_CM_HMAC_SHA1_80: u16 = 0x0001;

const SRTP_MASTER_KEY_LEN: usize = 16;
const SRTP_MASTER_SALT_LEN: usize = 14;
const SRTP_SESSION_KEY_LEN: usize = 16;
const SRTP_AUTH_KEY_LEN: usize = 20;
const SRTP_SALT_LEN: usize = 14;
/// Length of the HMAC-SHA1-80 authentication tag appended to SRTP and SRTCP packets.
pub const SRTP_AUTH_TAG_LEN: usize = 10;
/// Length of the E flag + SRTCP index word appended to SRTCP packets.
pub const SRTCP_INDEX_LEN: usize = 4;
/// Total bytes appended to an RTCP packet by SRTCP protection.
pub const SRTCP_TRAILER_LEN: usize = SRTCP_INDEX_LEN + SRTP_AUTH_TAG_LEN;

const SRTP_LABEL_RTP_ENC: u8 = 0x00;
const SRTP_LABEL_RTP_AUTH: u8 = 0x01;
const SRTP_LABEL_RTP_SALT: u8 = 0x02;
const SRTP_LABEL_RTCP_ENC: u8 = 0x03;
const SRTP_LABEL_RTCP_AUTH: u8 = 0x04;
const SRTP_LABEL_RTCP_SALT: u8 = 0x05;

/// Number of SSRCs tracked per direction (separately for RTP and RTCP).
pub const SRTP_MAX_SSRCS: usize = 16;
/// Size of the replay window in packets.
pub const SRTP_REPLAY_WINDOW: u64 = 64;

type Aes128Ctr = ctr::Ctr128BE<Aes128>;
type Aes128CtrCore = ctr::CtrCore<Aes128, ctr::flavors::Ctr128BE>;
type HmacSha1 = Hmac<Sha1>;

/// Error of an SRTP operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrtpError {
    /// Key material, lengths or buffer capacity are invalid.
    InvalidArgument,
    /// The RTP or RTCP header is malformed.
    MalformedHeader,
    /// All SSRC slots of the direction are in use.
    NoSsrcSlot,
    /// The rollover counter would wrap.
    RocOverflow,
    /// The packet is older than the replay window.
    TooOld,
    /// The packet index was already seen.
    Replayed,
    /// The authentication tag does not match.
    AuthFailed,
    /// The 31-bit SRTCP index space is exhausted.
    IndexExhausted,
    /// A cipher or key derivation step failed.
    Crypto,
}

impl core::fmt::Display for SrtpError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            SrtpError::InvalidArgument => "invalid argument",
            SrtpError::MalformedHeader => "malformed header",
            SrtpError::NoSsrcSlot => "no free SSRC slot",
            SrtpError::RocOverflow => "rollover counter overflow",
            SrtpError::TooOld => "packet outside replay window",
            SrtpError::Replayed => "replayed packet",
            SrtpError::AuthFailed => "authentication failed",
            SrtpError::IndexExhausted => "SRTCP index exhausted",
            SrtpError::Crypto => "crypto failure",
        };
        f.write_str(s)
    }
}

impl std::error::Error for SrtpError {}

/// SRTP master keys exported from the DTLS handshake (key followed by salt, per direction).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SrtpKeys {
    /// Negotiated protection profile, `SRTP_AES128_CM_HMAC_SHA1_80`.
    pub profile: u16,
    /// Local master key (16 bytes) followed by local master salt (14 bytes).
    pub local_key: [u8; 32],
    /// Number of valid bytes in `local_key` (key + salt).
    pub local_key_len: usize,
    /// Remote master key (16 bytes) followed by remote master salt (14 bytes).
    pub remote_key: [u8; 32],
    /// Number of valid bytes in `remote_key` (key + salt).
    pub remote_key_len: usize,
}

impl core::fmt::Debug for SrtpKeys {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SrtpKeys")
            .field("profile", &self.profile)
            .field("local_key_len", &self.local_key_len)
            .field("remote_key_len", &self.remote_key_len)
            .finish_non_exhaustive()
    }
}

impl Drop for SrtpKeys {
    fn drop(&mut self) {
        zeroize(&mut self.local_key);
        zeroize(&mut self.remote_key);
    }
}

#[derive(Clone, Copy, Default)]
struct RtpSsrc {
    used: bool,
    ssrc: u32,
    initialized: bool,
    roc: u32,
    s_l: u16,
    /// bit 0 = (roc, s_l); bit k = top - k
    replay_mask: u64,
}

#[derive(Clone, Copy, Default)]
struct RtcpSsrc {
    used: bool,
    ssrc: u32,
    initialized: bool,
    /// TX: next 31-bit SRTCP index
    next_index: u32,
    /// RX: highest authenticated 31-bit SRTCP index
    max_index: u32,
    /// RX: bit 0 = max_index; bit k = max_index - k
    replay_mask: u64,
}

struct DirCtx {
    rtp_aes: Aes128,
    rtcp_aes: Aes128,
    rtp_hmac: HmacSha1,
    rtcp_hmac: HmacSha1,
    rtp_salt: [u8; SRTP_SALT_LEN],
    rtcp_salt: [u8; SRTP_SALT_LEN],
    rtp_ssrcs: [RtpSsrc; SRTP_MAX_SSRCS],
    rtcp_ssrcs: [RtcpSsrc; SRTP_MAX_SSRCS],
}

impl Drop for DirCtx {
    fn drop(&mut self) {
        zeroize(&mut self.rtp_salt);
        zeroize(&mut self.rtcp_salt);
        self.rtp_ssrcs = [RtpSsrc::default(); SRTP_MAX_SSRCS];
        self.rtcp_ssrcs = [RtcpSsrc::default(); SRTP_MAX_SSRCS];
    }
}

/// SRTP/SRTCP session: one transmit and one receive context, each behind its own lock.
pub struct Srtp {
    tx: Mutex<DirCtx>,
    rx: Mutex<DirCtx>,
}

impl core::fmt::Debug for Srtp {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Srtp").finish_non_exhaustive()
    }
}

#[inline]
fn read_be16(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

#[inline]
fn read_be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

#[inline]
fn write_be32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_be_bytes());
}

fn ct_memcmp(a: &[u8], b: &[u8]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff != 0
}

/// AES-128 in counter mode with a 128-bit big-endian counter starting at `iv`.
fn aes_ctr(aes: &Aes128, iv: &[u8; 16]) -> Aes128Ctr {
    StreamCipherCoreWrapper::from_core(Aes128CtrCore::inner_iv_init(aes.clone(), iv.into()))
}

/// RFC 3711 §4.3.1 & §4.3.3 PRF_n(k_master, x) with key_derivation_rate = 0 (r = 0).
fn srtp_kdf(
    master_aes: &Aes128,
    master_salt: &[u8; SRTP_MASTER_SALT_LEN],
    label: u8,
    out: &mut [u8],
) -> Result<(), SrtpError> {
    if out.len() > 32 {
        return Err(SrtpError::Crypto);
    }
    let mut iv = [0u8; 16];
    iv[..SRTP_MASTER_SALT_LEN].copy_from_slice(master_salt);
    // (label << 48) XOR master_salt in 14-byte big-endian salt
    iv[7] ^= label;
    out.fill(0);
    let mut c = aes_ctr(master_aes, &iv);
    c.apply_keystream(out);
    zeroize(&mut iv);
    Ok(())
}

/// Builds the RFC 3711 §4.1.1 16-byte AES-CM IV:
/// IV = (k_s << 16) XOR (ssrc << 64) XOR (index << 16).
fn srtp_build_iv(salt: &[u8; SRTP_SALT_LEN], ssrc: u32, index: u64, iv: &mut [u8; 16]) {
    iv[..SRTP_SALT_LEN].copy_from_slice(salt);
    iv[14] = 0;
    iv[15] = 0;

    let s = ssrc.to_be_bytes();
    iv[4] ^= s[0];
    iv[5] ^= s[1];
    iv[6] ^= s[2];
    iv[7] ^= s[3];

    let i = index.to_be_bytes();
    for k in 0..6 {
        iv[8 + k] ^= i[2 + k];
    }
}

fn srtp_ctr_crypt_inplace(
    aes: &Aes128,
    salt: &[u8; SRTP_SALT_LEN],
    ssrc: u32,
    index: u64,
    data: &mut [u8],
) -> Result<(), SrtpError> {
    if data.is_empty() {
        return Ok(());
    }
    let mut iv = [0u8; 16];
    srtp_build_iv(salt, ssrc, index, &mut iv);
    let mut c = aes_ctr(aes, &iv);
    c.apply_keystream(data);
    zeroize(&mut iv);
    Ok(())
}

fn srtp_compute_rtp_tag(
    hmac: &HmacSha1,
    pkt: &[u8],
    roc: u32,
    tag_out: &mut [u8],
) -> Result<(), SrtpError> {
    let mut m = hmac.clone();
    m.update(pkt);
    m.update(&roc.to_be_bytes());
    let mut digest: [u8; 20] = m.finalize().into_bytes().into();
    tag_out[..SRTP_AUTH_TAG_LEN].copy_from_slice(&digest[..SRTP_AUTH_TAG_LEN]);
    zeroize(&mut digest);
    Ok(())
}

fn srtp_compute_rtcp_tag(hmac: &HmacSha1, pkt: &[u8], tag_out: &mut [u8]) -> Result<(), SrtpError> {
    let mut m = hmac.clone();
    m.update(pkt);
    let mut digest: [u8; 20] = m.finalize().into_bytes().into();
    tag_out[..SRTP_AUTH_TAG_LEN].copy_from_slice(&digest[..SRTP_AUTH_TAG_LEN]);
    zeroize(&mut digest);
    Ok(())
}

/// Validates an RTP header per RFC 3550 within `limit` bytes of `buf`; returns
/// (header length, sequence number, SSRC).
fn srtp_parse_rtp_header(buf: &[u8], limit: usize) -> Result<(usize, u16, u32), SrtpError> {
    if limit < 12 || buf.len() < limit {
        return Err(SrtpError::MalformedHeader);
    }
    if (buf[0] >> 6) != 2 {
        return Err(SrtpError::MalformedHeader);
    }

    let cc = (buf[0] & 0x0F) as usize;
    let has_ext = (buf[0] & 0x10) != 0;
    let mut hdr_len = 12 + cc * 4;
    if hdr_len > limit {
        return Err(SrtpError::MalformedHeader);
    }
    if has_ext {
        if hdr_len + 4 > limit {
            return Err(SrtpError::MalformedHeader);
        }
        let ext_words = read_be16(&buf[hdr_len + 2..]) as usize;
        let ext_bytes = ext_words * 4;
        if ext_bytes > limit - (hdr_len + 4) {
            return Err(SrtpError::MalformedHeader);
        }
        hdr_len += 4 + ext_bytes;
    }

    Ok((hdr_len, read_be16(&buf[2..]), read_be32(&buf[8..])))
}

/// RFC 3711 Appendix A rollover counter estimation.
fn srtp_estimate_roc(roc: u32, s_l: u16, seq: u16) -> Result<u32, SrtpError> {
    if s_l < 32768 {
        if seq as i32 - s_l as i32 > 32768 {
            if roc == 0 {
                return Err(SrtpError::RocOverflow);
            }
            Ok(roc - 1)
        } else {
            Ok(roc)
        }
    } else if s_l as i32 - 32768 > seq as i32 {
        if roc == u32::MAX {
            return Err(SrtpError::RocOverflow);
        }
        Ok(roc + 1)
    } else {
        Ok(roc)
    }
}

fn find_rtp_ssrc(dir: &mut DirCtx, ssrc: u32, create: bool) -> Option<usize> {
    let mut free_slot = None;
    for (i, s) in dir.rtp_ssrcs.iter().enumerate() {
        if s.used {
            if s.ssrc == ssrc {
                return Some(i);
            }
        } else if free_slot.is_none() {
            free_slot = Some(i);
        }
    }
    if create {
        if let Some(i) = free_slot {
            dir.rtp_ssrcs[i] = RtpSsrc {
                used: true,
                ssrc,
                ..RtpSsrc::default()
            };
            return Some(i);
        }
    }
    None
}

fn has_free_rtp_ssrc(dir: &DirCtx) -> bool {
    dir.rtp_ssrcs.iter().any(|s| !s.used)
}

fn find_rtcp_ssrc(dir: &mut DirCtx, ssrc: u32, create: bool) -> Option<usize> {
    let mut free_slot = None;
    for (i, s) in dir.rtcp_ssrcs.iter().enumerate() {
        if s.used {
            if s.ssrc == ssrc {
                return Some(i);
            }
        } else if free_slot.is_none() {
            free_slot = Some(i);
        }
    }
    if create {
        if let Some(i) = free_slot {
            dir.rtcp_ssrcs[i] = RtcpSsrc {
                used: true,
                ssrc,
                ..RtcpSsrc::default()
            };
            return Some(i);
        }
    }
    None
}

fn has_free_rtcp_ssrc(dir: &DirCtx) -> bool {
    dir.rtcp_ssrcs.iter().any(|s| !s.used)
}

/// Checks a packet index delta against the replay window: too old or already seen fails.
fn replay_check(replay_mask: u64, delta: i64) -> Result<(), SrtpError> {
    if delta <= -(SRTP_REPLAY_WINDOW as i64) {
        return Err(SrtpError::TooOld);
    }
    if delta <= 0 {
        let shift = (-delta) as u32;
        if (replay_mask >> shift) & 1 != 0 {
            return Err(SrtpError::Replayed);
        }
    }
    Ok(())
}

/// Updates a replay mask for an accepted packet `delta` away from the current top.
fn replay_mask_update(replay_mask: u64, delta: i64) -> u64 {
    if delta > 0 {
        if delta as u64 >= SRTP_REPLAY_WINDOW {
            1
        } else {
            (replay_mask << (delta as u32)) | 1
        }
    } else {
        replay_mask | (1u64 << ((-delta) as u32))
    }
}

fn rtp_slot_commit(slot: &mut RtpSsrc, v: u32, seq: u16, delta: i64) {
    if !slot.initialized {
        slot.initialized = true;
        slot.roc = v;
        slot.s_l = seq;
        slot.replay_mask = 1;
    } else {
        if delta > 0 {
            slot.roc = v;
            slot.s_l = seq;
        }
        slot.replay_mask = replay_mask_update(slot.replay_mask, delta);
    }
}

fn srtp_dir_setup(master_key_salt: &[u8]) -> Result<DirCtx, SrtpError> {
    if master_key_salt.len() < SRTP_MASTER_KEY_LEN + SRTP_MASTER_SALT_LEN {
        return Err(SrtpError::InvalidArgument);
    }
    let master_key = &master_key_salt[..SRTP_MASTER_KEY_LEN];
    let mut master_salt = [0u8; SRTP_MASTER_SALT_LEN];
    master_salt.copy_from_slice(
        &master_key_salt[SRTP_MASTER_KEY_LEN..SRTP_MASTER_KEY_LEN + SRTP_MASTER_SALT_LEN],
    );

    let master_aes = Aes128::new_from_slice(master_key).map_err(|_| SrtpError::Crypto)?;

    let mut rtp_enc_key = [0u8; SRTP_SESSION_KEY_LEN];
    let mut rtp_auth_key = [0u8; SRTP_AUTH_KEY_LEN];
    let mut rtcp_enc_key = [0u8; SRTP_SESSION_KEY_LEN];
    let mut rtcp_auth_key = [0u8; SRTP_AUTH_KEY_LEN];
    let mut rtp_salt = [0u8; SRTP_SALT_LEN];
    let mut rtcp_salt = [0u8; SRTP_SALT_LEN];

    let result = (|| {
        srtp_kdf(
            &master_aes,
            &master_salt,
            SRTP_LABEL_RTP_ENC,
            &mut rtp_enc_key,
        )?;
        srtp_kdf(
            &master_aes,
            &master_salt,
            SRTP_LABEL_RTP_AUTH,
            &mut rtp_auth_key,
        )?;
        srtp_kdf(
            &master_aes,
            &master_salt,
            SRTP_LABEL_RTP_SALT,
            &mut rtp_salt,
        )?;
        srtp_kdf(
            &master_aes,
            &master_salt,
            SRTP_LABEL_RTCP_ENC,
            &mut rtcp_enc_key,
        )?;
        srtp_kdf(
            &master_aes,
            &master_salt,
            SRTP_LABEL_RTCP_AUTH,
            &mut rtcp_auth_key,
        )?;
        srtp_kdf(
            &master_aes,
            &master_salt,
            SRTP_LABEL_RTCP_SALT,
            &mut rtcp_salt,
        )?;

        let rtp_aes = Aes128::new_from_slice(&rtp_enc_key).map_err(|_| SrtpError::Crypto)?;
        let rtcp_aes = Aes128::new_from_slice(&rtcp_enc_key).map_err(|_| SrtpError::Crypto)?;
        let rtp_hmac =
            <HmacSha1 as KeyInit>::new_from_slice(&rtp_auth_key).map_err(|_| SrtpError::Crypto)?;
        let rtcp_hmac =
            <HmacSha1 as KeyInit>::new_from_slice(&rtcp_auth_key).map_err(|_| SrtpError::Crypto)?;
        Ok(DirCtx {
            rtp_aes,
            rtcp_aes,
            rtp_hmac,
            rtcp_hmac,
            rtp_salt,
            rtcp_salt,
            rtp_ssrcs: [RtpSsrc::default(); SRTP_MAX_SSRCS],
            rtcp_ssrcs: [RtcpSsrc::default(); SRTP_MAX_SSRCS],
        })
    })();

    zeroize(&mut master_salt);
    zeroize(&mut rtp_enc_key);
    zeroize(&mut rtp_auth_key);
    zeroize(&mut rtcp_enc_key);
    zeroize(&mut rtcp_auth_key);
    zeroize(&mut rtp_salt);
    zeroize(&mut rtcp_salt);
    result
}

/// One-time global initialization; nothing to do, always succeeds.
pub fn srtp_global_init() -> Result<(), SrtpError> {
    Ok(())
}

fn lock(m: &Mutex<DirCtx>) -> MutexGuard<'_, DirCtx> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Srtp {
    /// Derives the session keys of both directions from DTLS-exported master keys.
    pub fn create(keys: &SrtpKeys) -> Result<Srtp, SrtpError> {
        if keys.local_key_len < 30 || keys.remote_key_len < 30 {
            return Err(SrtpError::InvalidArgument);
        }
        let tx = srtp_dir_setup(&keys.local_key)?;
        let rx = srtp_dir_setup(&keys.remote_key)?;
        Ok(Srtp {
            tx: Mutex::new(tx),
            rx: Mutex::new(rx),
        })
    }

    /// Encrypts and authenticates the RTP packet in `buf[..len]` in place, appending the
    /// 10-byte tag; `buf.len()` is the capacity. Returns the protected length.
    pub fn protect_rtp(&self, buf: &mut [u8], len: usize) -> Result<usize, SrtpError> {
        let max_cap = buf.len();
        if len < 12 || max_cap < SRTP_AUTH_TAG_LEN || len > max_cap - SRTP_AUTH_TAG_LEN {
            return Err(SrtpError::InvalidArgument);
        }

        let pkt_len = len;
        let (hdr_len, seq, ssrc) = srtp_parse_rtp_header(buf, pkt_len)?;

        let mut guard = lock(&self.tx);
        let dir = &mut *guard;

        let idx = find_rtp_ssrc(dir, ssrc, true).ok_or(SrtpError::NoSsrcSlot)?;
        let slot = dir.rtp_ssrcs[idx];

        let mut v = 0u32;
        let mut delta = 0i64;
        if slot.initialized {
            v = srtp_estimate_roc(slot.roc, slot.s_l, seq)?;
            let pkt_idx_chk = ((v as u64) << 16) | seq as u64;
            let top_idx = ((slot.roc as u64) << 16) | slot.s_l as u64;
            delta = pkt_idx_chk as i64 - top_idx as i64;
            replay_check(slot.replay_mask, delta)?;
        }

        let pkt_idx = ((v as u64) << 16) | seq as u64;

        srtp_ctr_crypt_inplace(
            &dir.rtp_aes,
            &dir.rtp_salt,
            ssrc,
            pkt_idx,
            &mut buf[hdr_len..pkt_len],
        )?;
        let (pkt, tail) = buf.split_at_mut(pkt_len);
        srtp_compute_rtp_tag(&dir.rtp_hmac, pkt, v, tail)?;

        rtp_slot_commit(&mut dir.rtp_ssrcs[idx], v, seq, delta);
        Ok(pkt_len + SRTP_AUTH_TAG_LEN)
    }

    /// Verifies and decrypts the SRTP packet `buf` in place. Returns the RTP length (the
    /// tag is stripped).
    pub fn unprotect_rtp(&self, buf: &mut [u8]) -> Result<usize, SrtpError> {
        let total_len = buf.len();
        if total_len < 12 + SRTP_AUTH_TAG_LEN {
            return Err(SrtpError::InvalidArgument);
        }

        let auth_len = total_len - SRTP_AUTH_TAG_LEN;
        let (hdr_len, seq, ssrc) = srtp_parse_rtp_header(buf, auth_len)?;

        let mut guard = lock(&self.rx);
        let dir = &mut *guard;

        let found = find_rtp_ssrc(dir, ssrc, false);
        if found.is_none() && !has_free_rtp_ssrc(dir) {
            return Err(SrtpError::NoSsrcSlot);
        }

        let mut v = 0u32;
        let mut delta = 0i64;
        if let Some(i) = found {
            let slot = dir.rtp_ssrcs[i];
            if slot.initialized {
                v = srtp_estimate_roc(slot.roc, slot.s_l, seq)?;
                let pkt_idx = ((v as u64) << 16) | seq as u64;
                let top_idx = ((slot.roc as u64) << 16) | slot.s_l as u64;
                delta = pkt_idx as i64 - top_idx as i64;
                replay_check(slot.replay_mask, delta)?;
            }
        }

        // Verify the HMAC-SHA1-80 tag in constant time before decrypting or updating state.
        let mut expected_tag = [0u8; SRTP_AUTH_TAG_LEN];
        let auth = srtp_compute_rtp_tag(&dir.rtp_hmac, &buf[..auth_len], v, &mut expected_tag);
        if auth.is_err() || ct_memcmp(&expected_tag, &buf[auth_len..]) {
            zeroize(&mut expected_tag);
            return Err(SrtpError::AuthFailed);
        }
        zeroize(&mut expected_tag);

        let pkt_idx = ((v as u64) << 16) | seq as u64;
        srtp_ctr_crypt_inplace(
            &dir.rtp_aes,
            &dir.rtp_salt,
            ssrc,
            pkt_idx,
            &mut buf[hdr_len..auth_len],
        )?;

        // Commit SSRC state and replay window only after authentication and decryption.
        let slot = match found {
            Some(i) => Some(i),
            None => find_rtp_ssrc(dir, ssrc, true),
        };
        if let Some(i) = slot {
            rtp_slot_commit(&mut dir.rtp_ssrcs[i], v, seq, delta);
        }

        Ok(auth_len)
    }

    /// Encrypts and authenticates the RTCP packet in `buf[..len]` in place, appending the
    /// E flag + SRTCP index and the 10-byte tag; `buf.len()` is the capacity. Returns the
    /// protected length.
    pub fn protect_rtcp(&self, buf: &mut [u8], len: usize) -> Result<usize, SrtpError> {
        let max_cap = buf.len();
        if len < 8 || max_cap < SRTCP_TRAILER_LEN || len > max_cap - SRTCP_TRAILER_LEN {
            return Err(SrtpError::InvalidArgument);
        }
        if (buf[0] >> 6) != 2 {
            return Err(SrtpError::MalformedHeader);
        }

        let rtcp_len = len;
        let ssrc = read_be32(&buf[4..]);

        let mut guard = lock(&self.tx);
        let dir = &mut *guard;

        let idx = find_rtcp_ssrc(dir, ssrc, true).ok_or(SrtpError::NoSsrcSlot)?;
        if dir.rtcp_ssrcs[idx].next_index >= 0x8000_0000 {
            return Err(SrtpError::IndexExhausted);
        }

        let srtcp_index = dir.rtcp_ssrcs[idx].next_index;
        srtp_ctr_crypt_inplace(
            &dir.rtcp_aes,
            &dir.rtcp_salt,
            ssrc,
            srtcp_index as u64,
            &mut buf[8..rtcp_len],
        )?;
        write_be32(&mut buf[rtcp_len..], 0x8000_0000 | srtcp_index);
        let (pkt, tail) = buf.split_at_mut(rtcp_len + SRTCP_INDEX_LEN);
        srtp_compute_rtcp_tag(&dir.rtcp_hmac, pkt, tail)?;

        let slot = &mut dir.rtcp_ssrcs[idx];
        slot.initialized = true;
        slot.next_index = srtcp_index + 1;
        Ok(rtcp_len + SRTCP_TRAILER_LEN)
    }

    /// Verifies and (if the E flag is set) decrypts the SRTCP packet `buf` in place.
    /// Returns the RTCP length (index and tag are stripped).
    pub fn unprotect_rtcp(&self, buf: &mut [u8]) -> Result<usize, SrtpError> {
        let total_len = buf.len();
        if total_len < 8 + SRTCP_TRAILER_LEN {
            return Err(SrtpError::InvalidArgument);
        }
        if (buf[0] >> 6) != 2 {
            return Err(SrtpError::MalformedHeader);
        }

        let auth_len = total_len - SRTP_AUTH_TAG_LEN;
        let rtcp_len = auth_len - SRTCP_INDEX_LEN;
        let ssrc = read_be32(&buf[4..]);
        let e_and_index = read_be32(&buf[rtcp_len..]);
        let encrypted = (e_and_index & 0x8000_0000) != 0;
        let srtcp_index = e_and_index & 0x7FFF_FFFF;

        let mut guard = lock(&self.rx);
        let dir = &mut *guard;

        let found = find_rtcp_ssrc(dir, ssrc, false);
        if found.is_none() && !has_free_rtcp_ssrc(dir) {
            return Err(SrtpError::NoSsrcSlot);
        }

        let mut delta = 0i64;
        if let Some(i) = found {
            let slot = dir.rtcp_ssrcs[i];
            if slot.initialized {
                delta = srtcp_index as i64 - slot.max_index as i64;
                replay_check(slot.replay_mask, delta)?;
            }
        }

        // Verify the HMAC-SHA1-80 tag in constant time before decrypting or updating state.
        let mut expected_tag = [0u8; SRTP_AUTH_TAG_LEN];
        let auth = srtp_compute_rtcp_tag(&dir.rtcp_hmac, &buf[..auth_len], &mut expected_tag);
        if auth.is_err() || ct_memcmp(&expected_tag, &buf[auth_len..]) {
            zeroize(&mut expected_tag);
            return Err(SrtpError::AuthFailed);
        }
        zeroize(&mut expected_tag);

        if encrypted && rtcp_len > 8 {
            srtp_ctr_crypt_inplace(
                &dir.rtcp_aes,
                &dir.rtcp_salt,
                ssrc,
                srtcp_index as u64,
                &mut buf[8..rtcp_len],
            )?;
        }

        // Commit SSRC state and replay window only after authentication and decryption.
        let slot = match found {
            Some(i) => Some(i),
            None => find_rtcp_ssrc(dir, ssrc, true),
        };
        if let Some(i) = slot {
            let slot = &mut dir.rtcp_ssrcs[i];
            if !slot.initialized {
                slot.initialized = true;
                slot.max_index = srtcp_index;
                slot.replay_mask = 1;
            } else {
                if delta > 0 {
                    slot.max_index = srtcp_index;
                }
                slot.replay_mask = replay_mask_update(slot.replay_mask, delta);
            }
        }

        Ok(rtcp_len)
    }
}

/// Encrypts one block with AES-128 (used by tests to cross-check the keystream).
#[cfg(test)]
fn aes128_block(key: &[u8; 16], block: &mut [u8; 16]) {
    use aes::cipher::BlockCipherEncrypt;
    let aes = Aes128::new(key.into());
    aes.encrypt_block(block.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc3711_b2_aes_cm_keystream() {
        let key: [u8; 16] = hex("2B7E151628AED2A6ABF7158809CF4F3C").try_into().unwrap();
        let salt: [u8; 14] = hex("F0F1F2F3F4F5F6F7F8F9FAFBFCFD").try_into().unwrap();
        let aes = Aes128::new(&key.into());
        let mut ks = [0u8; 48];
        srtp_ctr_crypt_inplace(&aes, &salt, 0, 0, &mut ks).unwrap();
        let expected = hex("E03EAD0935C95E80E166B16DD92B4EB4
             D23513162B02D0F72A43A2FE4A5F97AB
             41E95B3BB0A2E8DD477901E4FCA894C0");
        assert_eq!(&ks[..], &expected[..]);
        // Counter block 0xFEFF of RFC 3711 B.2.
        let mut blk: [u8; 16] = hex("F0F1F2F3F4F5F6F7F8F9FAFBFCFDFEFF").try_into().unwrap();
        aes128_block(&key, &mut blk);
        assert_eq!(&blk[..], &hex("EC8CDF7398607CB0F2D21675EA9EA1E4")[..]);
    }

    #[test]
    fn rfc3711_b3_key_derivation() {
        let master_key = hex("E1F97A0D3E018BE0D64FA32C06DE4139");
        let master_salt: [u8; 14] = hex("0EC675AD498AFEEBB6960B3AABE6").try_into().unwrap();
        let aes = Aes128::new_from_slice(&master_key).unwrap();

        let mut k_e = [0u8; 16];
        srtp_kdf(&aes, &master_salt, SRTP_LABEL_RTP_ENC, &mut k_e).unwrap();
        assert_eq!(&k_e[..], &hex("C61E7A93744F39EE10734AFE3FF7A087")[..]);

        let mut k_s = [0u8; 14];
        srtp_kdf(&aes, &master_salt, SRTP_LABEL_RTP_SALT, &mut k_s).unwrap();
        assert_eq!(&k_s[..], &hex("30CBBC08863D8C85D49DB34A9AE1")[..]);

        let mut k_a = [0u8; 32];
        srtp_kdf(&aes, &master_salt, SRTP_LABEL_RTP_AUTH, &mut k_a).unwrap();
        assert_eq!(
            &k_a[..],
            &hex("CEBE321F6FF7716B6FD4AB49AF256A156D38BAA48F0A0ACF3C34E2359E6CDBCE")[..]
        );

        let mut too_long = [0u8; 33];
        assert_eq!(
            srtp_kdf(&aes, &master_salt, SRTP_LABEL_RTP_AUTH, &mut too_long),
            Err(SrtpError::Crypto)
        );
    }

    #[test]
    fn build_iv_layout() {
        let salt = [0u8; 14];
        let mut iv = [0u8; 16];
        srtp_build_iv(&salt, 0xCAFEBABE, 0x0000_1234_5678_9ABC, &mut iv);
        assert_eq!(
            iv,
            [0, 0, 0, 0, 0xCA, 0xFE, 0xBA, 0xBE, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0, 0]
        );
    }

    #[test]
    fn estimate_roc_appendix_a() {
        assert_eq!(srtp_estimate_roc(5, 100, 200), Ok(5));
        assert_eq!(srtp_estimate_roc(5, 100, 100 + 32768), Ok(5));
        assert_eq!(srtp_estimate_roc(5, 100, 100 + 32769), Ok(4));
        assert_eq!(
            srtp_estimate_roc(0, 100, 100 + 32769),
            Err(SrtpError::RocOverflow)
        );
        assert_eq!(srtp_estimate_roc(5, 65535, 0), Ok(6));
        assert_eq!(srtp_estimate_roc(5, 40000, 40000 - 32768), Ok(5));
        assert_eq!(srtp_estimate_roc(5, 40000, 40000 - 32769), Ok(6));
        assert_eq!(
            srtp_estimate_roc(u32::MAX, 65535, 0),
            Err(SrtpError::RocOverflow)
        );
    }

    fn test_keys() -> SrtpKeys {
        let mut k = SrtpKeys {
            profile: SRTP_AES128_CM_HMAC_SHA1_80,
            local_key_len: 30,
            remote_key_len: 30,
            ..SrtpKeys::default()
        };
        for i in 0..30 {
            k.local_key[i] = i as u8;
            k.remote_key[i] = 0x80 | i as u8;
        }
        k
    }

    #[test]
    fn srtcp_index_exhaustion() {
        let s = Srtp::create(&test_keys()).unwrap();
        let mut pkt = [0u8; 64];
        pkt[0] = 0x80;
        pkt[1] = 200;
        pkt[7] = 1;
        assert_eq!(s.protect_rtcp(&mut pkt, 8), Ok(22));
        {
            let mut g = lock(&s.tx);
            let i = find_rtcp_ssrc(&mut g, 1, false).unwrap();
            g.rtcp_ssrcs[i].next_index = 0x7FFF_FFFF;
        }
        let mut pkt2 = [0u8; 64];
        pkt2[0] = 0x80;
        pkt2[7] = 1;
        assert_eq!(s.protect_rtcp(&mut pkt2, 8), Ok(22));
        assert_eq!(read_be32(&pkt2[8..]), 0xFFFF_FFFF);
        pkt2[0] = 0x80;
        assert_eq!(s.protect_rtcp(&mut pkt2, 8), Err(SrtpError::IndexExhausted));
    }

    #[test]
    fn roc_overflow_on_tx() {
        let s = Srtp::create(&test_keys()).unwrap();
        let mut pkt = [0u8; 64];
        pkt[0] = 0x80;
        pkt[11] = 7;
        pkt[2] = 0xFF;
        pkt[3] = 0xFF;
        assert!(s.protect_rtp(&mut pkt, 12).is_ok());
        {
            let mut g = lock(&s.tx);
            let i = find_rtp_ssrc(&mut g, 7, false).unwrap();
            g.rtp_ssrcs[i].roc = u32::MAX;
        }
        let mut pkt2 = [0u8; 64];
        pkt2[0] = 0x80;
        pkt2[11] = 7;
        assert_eq!(s.protect_rtp(&mut pkt2, 12), Err(SrtpError::RocOverflow));
    }
}
