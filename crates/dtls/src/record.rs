//! DTLS 1.2 record layer: header parsing, anti-replay window, AES-128-GCM protection.

use aes_gcm::aead::{AeadInOut, Nonce, Tag};
use aes_gcm::{Aes128Gcm, KeyInit};

/// Record header length (type, version, epoch, sequence number, length).
pub(crate) const REC_HDR_LEN: usize = 13;
/// Handshake message header length in DTLS.
pub(crate) const HS_HDR_LEN: usize = 12;
/// GCM explicit nonce length carried in each protected record.
pub(crate) const EXPLICIT_NONCE_LEN: usize = 8;
/// GCM authentication tag length.
pub(crate) const GCM_TAG_LEN: usize = 16;

pub(crate) const CT_CHANGE_CIPHER_SPEC: u8 = 20;
pub(crate) const CT_ALERT: u8 = 21;
pub(crate) const CT_HANDSHAKE: u8 = 22;
pub(crate) const CT_APPLICATION_DATA: u8 = 23;

/// DTLS 1.2 wire version.
pub(crate) const DTLS12: [u8; 2] = [0xFE, 0xFD];

/// Largest record body accepted (TLS plaintext limit plus expansion).
const MAX_RECORD_BODY: usize = 16384 + 2048;

/// A record parsed out of a datagram.
pub(crate) struct Record<'a> {
    pub(crate) ctype: u8,
    pub(crate) version: [u8; 2],
    pub(crate) epoch: u16,
    pub(crate) seq: u64,
    pub(crate) body: &'a [u8],
    /// The whole record, header included.
    pub(crate) raw: &'a [u8],
}

/// Parses the record at the start of `buf`; `None` means the rest of the datagram is invalid.
pub(crate) fn parse_record(buf: &[u8]) -> Option<Record<'_>> {
    if buf.len() < REC_HDR_LEN {
        return None;
    }
    let ctype = buf[0];
    if !(CT_CHANGE_CIPHER_SPEC..=CT_APPLICATION_DATA).contains(&ctype) {
        return None;
    }
    if buf[1] != 0xFE {
        return None;
    }
    let epoch = u16::from_be_bytes([buf[3], buf[4]]);
    let mut seq = 0u64;
    for b in &buf[5..11] {
        seq = (seq << 8) | u64::from(*b);
    }
    let len = usize::from(u16::from_be_bytes([buf[11], buf[12]]));
    if len > MAX_RECORD_BODY || REC_HDR_LEN + len > buf.len() {
        return None;
    }
    Some(Record {
        ctype,
        version: [buf[1], buf[2]],
        epoch,
        seq,
        body: &buf[REC_HDR_LEN..REC_HDR_LEN + len],
        raw: &buf[..REC_HDR_LEN + len],
    })
}

/// Writes a record header.
fn header(ctype: u8, epoch: u16, seq: u64, len: usize) -> [u8; REC_HDR_LEN] {
    let s = seq.to_be_bytes();
    let e = epoch.to_be_bytes();
    let l = (len as u16).to_be_bytes();
    [
        ctype, DTLS12[0], DTLS12[1], e[0], e[1], s[2], s[3], s[4], s[5], s[6], s[7], l[0], l[1],
    ]
}

/// Appends an unprotected (epoch 0) record to `out`.
pub(crate) fn write_plain(out: &mut Vec<u8>, ctype: u8, seq: u64, body: &[u8]) {
    out.extend_from_slice(&header(ctype, 0, seq, body.len()));
    out.extend_from_slice(body);
}

/// 64-entry sliding anti-replay window over record sequence numbers.
#[derive(Default, Clone)]
pub(crate) struct ReplayWindow {
    top: Option<u64>,
    bits: u64,
}

impl ReplayWindow {
    /// True when `seq` is new and inside the window.
    pub(crate) fn check(&self, seq: u64) -> bool {
        match self.top {
            None => true,
            Some(top) if seq > top => true,
            Some(top) => {
                let off = top - seq;
                off < 64 && (self.bits >> off) & 1 == 0
            }
        }
    }

    /// Marks `seq` as received.
    pub(crate) fn update(&mut self, seq: u64) {
        match self.top {
            None => {
                self.top = Some(seq);
                self.bits = 1;
            }
            Some(top) if seq > top => {
                let shift = seq - top;
                self.bits = if shift >= 64 { 0 } else { self.bits << shift };
                self.bits |= 1;
                self.top = Some(seq);
            }
            Some(top) => {
                let off = top - seq;
                if off < 64 {
                    self.bits |= 1u64 << off;
                }
            }
        }
    }
}

/// Epoch 1 traffic protection with TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256.
pub(crate) struct Cipher {
    write: Aes128Gcm,
    write_iv: [u8; 4],
    read: Aes128Gcm,
    read_iv: [u8; 4],
}

impl Cipher {
    /// Builds both directions from the 40-byte key block.
    pub(crate) fn from_key_block(kb: &[u8; 40], is_client: bool) -> Option<Cipher> {
        let client_key = &kb[0..16];
        let server_key = &kb[16..32];
        let mut client_iv = [0u8; 4];
        client_iv.copy_from_slice(&kb[32..36]);
        let mut server_iv = [0u8; 4];
        server_iv.copy_from_slice(&kb[36..40]);
        let (wk, wiv, rk, riv) = if is_client {
            (client_key, client_iv, server_key, server_iv)
        } else {
            (server_key, server_iv, client_key, client_iv)
        };
        Some(Cipher {
            write: Aes128Gcm::new_from_slice(wk).ok()?,
            write_iv: wiv,
            read: Aes128Gcm::new_from_slice(rk).ok()?,
            read_iv: riv,
        })
    }

    /// Appends a protected record carrying `plain` to `out`.
    pub(crate) fn seal(
        &self,
        out: &mut Vec<u8>,
        ctype: u8,
        epoch: u16,
        seq: u64,
        plain: &[u8],
    ) -> Option<()> {
        let ctr = ctr_bytes(epoch, seq);
        let nonce = gcm_nonce(&self.write_iv, &ctr);
        let aad = aad(&ctr, ctype, DTLS12, plain.len());
        let mut buf = plain.to_vec();
        let tag = self
            .write
            .encrypt_inout_detached(&nonce, &aad, buf.as_mut_slice().into())
            .ok()?;
        out.extend_from_slice(&header(
            ctype,
            epoch,
            seq,
            EXPLICIT_NONCE_LEN + buf.len() + GCM_TAG_LEN,
        ));
        out.extend_from_slice(&ctr);
        out.extend_from_slice(&buf);
        out.extend_from_slice(&tag);
        Some(())
    }

    /// Decrypts and authenticates a protected record; `None` if it does not verify.
    pub(crate) fn open(&self, rec: &Record<'_>) -> Option<Vec<u8>> {
        if rec.body.len() < EXPLICIT_NONCE_LEN + GCM_TAG_LEN {
            return None;
        }
        let ctr = ctr_bytes(rec.epoch, rec.seq);
        let mut explicit = [0u8; 8];
        explicit.copy_from_slice(&rec.body[..EXPLICIT_NONCE_LEN]);
        let nonce = gcm_nonce(&self.read_iv, &explicit);
        let ct_len = rec.body.len() - EXPLICIT_NONCE_LEN - GCM_TAG_LEN;
        let aad = aad(&ctr, rec.ctype, rec.version, ct_len);
        let mut buf = rec.body[EXPLICIT_NONCE_LEN..EXPLICIT_NONCE_LEN + ct_len].to_vec();
        let tag = Tag::<Aes128Gcm>::try_from(&rec.body[EXPLICIT_NONCE_LEN + ct_len..]).ok()?;
        self.read
            .decrypt_inout_detached(&nonce, &aad, buf.as_mut_slice().into(), &tag)
            .ok()?;
        Some(buf)
    }
}

/// The 8-byte record counter: epoch followed by the 48-bit sequence number.
fn ctr_bytes(epoch: u16, seq: u64) -> [u8; 8] {
    let mut c = (seq & 0x0000_FFFF_FFFF_FFFF).to_be_bytes();
    c[..2].copy_from_slice(&epoch.to_be_bytes());
    c
}

fn gcm_nonce(iv: &[u8; 4], explicit: &[u8; 8]) -> Nonce<Aes128Gcm> {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(iv);
    n[4..].copy_from_slice(explicit);
    Nonce::<Aes128Gcm>::from(n)
}

fn aad(ctr: &[u8; 8], ctype: u8, version: [u8; 2], len: usize) -> [u8; 13] {
    let l = (len as u16).to_be_bytes();
    let mut a = [0u8; 13];
    a[..8].copy_from_slice(ctr);
    a[8] = ctype;
    a[9..11].copy_from_slice(&version);
    a[11..].copy_from_slice(&l);
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_window() {
        let mut w = ReplayWindow::default();
        assert!(w.check(5));
        w.update(5);
        assert!(!w.check(5));
        assert!(w.check(4));
        w.update(4);
        assert!(!w.check(4));
        w.update(100);
        assert!(!w.check(36));
        assert!(w.check(37));
        assert!(w.check(101));
    }

    #[test]
    fn seal_open_round_trip() {
        let mut kb = [0u8; 40];
        for (i, b) in kb.iter_mut().enumerate() {
            *b = i as u8;
        }
        let c = Cipher::from_key_block(&kb, true).unwrap();
        let s = Cipher::from_key_block(&kb, false).unwrap();
        let mut out = Vec::new();
        c.seal(&mut out, CT_APPLICATION_DATA, 1, 7, b"hello")
            .unwrap();
        assert_eq!(out.len(), REC_HDR_LEN + 8 + 5 + 16);
        let rec = parse_record(&out).unwrap();
        assert_eq!(s.open(&rec).unwrap(), b"hello");
        out[REC_HDR_LEN + 9] ^= 1;
        let rec = parse_record(&out).unwrap();
        assert!(s.open(&rec).is_none());
    }
}
