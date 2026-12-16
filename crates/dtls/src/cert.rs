//! Self-signed ECDSA P-256 certificate (DER), its SHA-256 fingerprint, and peer key extraction.

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey, VerifyingKey};

use crate::crypto::{random_bytes, sha256};

/// DER `[0] { INTEGER 2 }`: X.509 v3.
const V3_VERSION: [u8; 5] = [0xA0, 0x03, 0x02, 0x01, 0x02];
/// DER `SEQUENCE { OID 1.2.840.10045.4.3.2 }`: ecdsa-with-SHA256.
pub(crate) const SIG_ALG_ECDSA_SHA256: [u8; 12] = [
    0x30, 0x0A, 0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02,
];
/// DER `SEQUENCE { OID ecPublicKey, OID prime256v1 }`.
const SPKI_ALG_P256: [u8; 21] = [
    0x30, 0x13, 0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, 0x06, 0x08, 0x2A, 0x86, 0x48,
    0xCE, 0x3D, 0x03, 0x01, 0x07,
];
/// Common name of the issuer and subject.
const COMMON_NAME: &[u8] = b"WebRTC";
const NOT_BEFORE: &[u8] = b"200101000000Z";
const NOT_AFTER: &[u8] = b"491231235959Z";

/// The local certificate, its private key and its fingerprint.
pub(crate) struct LocalCert {
    pub(crate) der: Vec<u8>,
    pub(crate) key: SigningKey,
    pub(crate) fingerprint: String,
}

/// Appends a DER length.
fn put_len(out: &mut Vec<u8>, len: usize) -> Option<()> {
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.extend_from_slice(&[0x81, len as u8]);
    } else if len <= 0xFFFF {
        out.extend_from_slice(&[0x82, (len >> 8) as u8, len as u8]);
    } else {
        return None;
    }
    Some(())
}

/// Encodes one DER TLV.
fn tlv(tag: u8, content: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(content.len() + 4);
    out.push(tag);
    put_len(&mut out, content.len())?;
    out.extend_from_slice(content);
    Some(out)
}

/// Encodes a BIT STRING with zero unused bits.
fn bit_string(bits: &[u8]) -> Option<Vec<u8>> {
    let mut content = Vec::with_capacity(bits.len() + 1);
    content.push(0x00);
    content.extend_from_slice(bits);
    tlv(0x03, &content)
}

/// `Name ::= SEQUENCE { SET { SEQUENCE { OID 2.5.4.3, UTF8String cn } } }`.
fn name_cn(cn: &[u8]) -> Option<Vec<u8>> {
    let mut atv = vec![0x06, 0x03, 0x55, 0x04, 0x03];
    atv.extend_from_slice(&tlv(0x0C, cn)?);
    tlv(0x30, &tlv(0x31, &tlv(0x30, &atv)?)?)
}

/// Generates a P-256 private key from the system random source.
fn generate_key() -> Option<SigningKey> {
    for _ in 0..8 {
        let mut d = [0u8; 32];
        random_bytes(&mut d);
        let key = SigningKey::from_slice(&d);
        crate::crypto::wipe(&mut d);
        if let Ok(k) = key {
            return Some(k);
        }
    }
    None
}

/// Generates the self-signed certificate (ECDSA P-256, ecdsa-with-SHA256, 2020-2049 validity).
pub(crate) fn generate_self_signed_cert() -> Option<LocalCert> {
    let key = generate_key()?;
    let point = key.verifying_key().to_sec1_point(false);
    let pub_bytes = point.as_bytes();
    if pub_bytes.len() != 65 {
        return None;
    }

    let mut serial = [0u8; 8];
    random_bytes(&mut serial);
    // Positive non-zero canonical DER INTEGER (MSB=0, first byte >= 0x01).
    serial[0] = (serial[0] & 0x7F) | 0x01;

    let name = name_cn(COMMON_NAME)?;
    let mut validity = tlv(0x17, NOT_BEFORE)?;
    validity.extend_from_slice(&tlv(0x17, NOT_AFTER)?);
    let mut spki = SPKI_ALG_P256.to_vec();
    spki.extend_from_slice(&bit_string(pub_bytes)?);

    let mut tbs_content = V3_VERSION.to_vec();
    tbs_content.extend_from_slice(&tlv(0x02, &serial)?);
    tbs_content.extend_from_slice(&SIG_ALG_ECDSA_SHA256);
    tbs_content.extend_from_slice(&name);
    tbs_content.extend_from_slice(&tlv(0x30, &validity)?);
    tbs_content.extend_from_slice(&name);
    tbs_content.extend_from_slice(&tlv(0x30, &spki)?);
    let tbs = tlv(0x30, &tbs_content)?;

    let sig: DerSignature = key.try_sign(&tbs).ok()?;

    let mut cert_content = tbs;
    cert_content.extend_from_slice(&SIG_ALG_ECDSA_SHA256);
    cert_content.extend_from_slice(&bit_string(sig.as_bytes())?);
    let der = tlv(0x30, &cert_content)?;

    // The certificate must parse back to its own key.
    peer_public_key(&der)?;

    let fingerprint = sha256_digest_text(&der);
    Some(LocalCert {
        der,
        key,
        fingerprint,
    })
}

/// SHA-256 of `der` as 32 upper-case hex pairs joined by colons (95 characters).
pub(crate) fn sha256_digest_text(der: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let digest = sha256(der);
    let mut out = String::with_capacity(95);
    for (i, b) in digest.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Splits one DER TLV off `input`: (tag, content, rest).
fn read_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *input.first()?;
    let first = *input.get(1)? as usize;
    let (len, hdr) = if first < 0x80 {
        (first, 2usize)
    } else {
        let n = first & 0x7F;
        if n == 0 || n > 3 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | (*input.get(2 + i)? as usize);
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    if end > input.len() {
        return None;
    }
    Some((tag, &input[hdr..end], &input[end..]))
}

/// Extracts the P-256 public key of an X.509 certificate; `None` if the DER is not a
/// certificate with an ecPublicKey/prime256v1 subject key.
pub(crate) fn peer_public_key(der: &[u8]) -> Option<VerifyingKey> {
    let (tag, cert, rest) = read_tlv(der)?;
    if tag != 0x30 || !rest.is_empty() {
        return None;
    }
    let (tag, tbs, after_tbs) = read_tlv(cert)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, _sig_alg, after_alg) = read_tlv(after_tbs)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, _sig, _) = read_tlv(after_alg)?;
    if tag != 0x03 {
        return None;
    }

    let mut p = tbs;
    let (mut tag, _, mut next) = read_tlv(p)?;
    if tag == 0xA0 {
        p = next;
        (tag, _, next) = read_tlv(p)?;
    }
    if tag != 0x02 {
        return None;
    }
    // signature, issuer, validity, subject
    for _ in 0..4 {
        let (t, _, n) = read_tlv(next)?;
        if t != 0x30 {
            return None;
        }
        next = n;
    }
    let (tag, spki, _) = read_tlv(next)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, alg, after) = read_tlv(spki)?;
    if tag != 0x30 || alg != &SPKI_ALG_P256[2..] {
        return None;
    }
    let (tag, bits, _) = read_tlv(after)?;
    if tag != 0x03 || bits.first() != Some(&0) {
        return None;
    }
    VerifyingKey::from_sec1_bytes(&bits[1..]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_cert_round_trips() {
        let c = generate_self_signed_cert().unwrap();
        assert_eq!(c.fingerprint.len(), 95);
        let k = peer_public_key(&c.der).unwrap();
        assert_eq!(&k, c.key.verifying_key());
        // Fixed layout: SEQUENCE, then TBS SEQUENCE starting with the v3 version tag.
        assert_eq!(c.der[0], 0x30);
        let (_, cert, _) = read_tlv(&c.der).unwrap();
        let (_, tbs, _) = read_tlv(cert).unwrap();
        assert_eq!(&tbs[..5], &V3_VERSION);
        assert_eq!(tbs[5], 0x02);
        assert_eq!(tbs[6], 8);
        assert!(tbs[7] & 0x80 == 0 && tbs[7] & 0x01 == 1);
    }

    #[test]
    fn fingerprint_format() {
        let fp = sha256_digest_text(b"abc");
        assert_eq!(
            fp,
            "BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"
        );
    }

    #[test]
    fn rejects_non_certificates() {
        assert!(peer_public_key(&[]).is_none());
        assert!(peer_public_key(&[0x30, 0x00]).is_none());
        assert!(peer_public_key(&[0x30, 0x81]).is_none());
    }
}
