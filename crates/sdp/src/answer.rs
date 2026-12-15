//! SDP answer generator.

use std::io::Write;

use crate::text::{is_ipv6_literal, starts_ci, until_nul};
use crate::{
    SdpAnswerParams, SdpDirection, SdpError, VideoCodec, ANSWER_MIN_CAP, FMTP_CAP, MAX_MSECTIONS,
};

/// Capacity of the BUNDLE tag list of the answer's `a=group:BUNDLE` line.
const BUNDLE_CAP: usize = 256;
/// Capacity of the sanitized H.265 fmtp buffer.
const SANITIZED_FMTP_CAP: usize = FMTP_CAP + 16;
/// RTCP CNAME written on every `a=ssrc:` line.
const SSRC_CNAME: &[u8] = b"poltrtc";

/// Growing output text.
struct Out(Vec<u8>);

impl Out {
    fn s(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }

    fn n(&mut self, v: impl std::fmt::Display) -> &mut Self {
        // Writing into a Vec cannot fail.
        let _ = write!(self.0, "{v}");
        self
    }
}

/// Copies the fmtp tokens, rewriting any `sprop-max-don-diff=` to `sprop-max-don-diff=0`,
/// truncated to `dst_cap - 1` bytes.
fn sanitize_h265_fmtp(src: &[u8], dst_cap: usize) -> Vec<u8> {
    let mut dst = Vec::new();
    if dst_cap == 0 {
        return dst;
    }
    let n = src.len();
    let mut p = 0;
    while p < n {
        while p < n && matches!(src[p], b' ' | b'\t' | b';') {
            p += 1;
        }
        if p >= n {
            break;
        }
        let semi = src[p..].iter().position(|&c| c == b';').map(|o| p + o);
        let mut tok_len = semi.map_or(n - p, |s| s - p);
        while tok_len > 0 && matches!(src[p + tok_len - 1], b' ' | b'\t') {
            tok_len -= 1;
        }
        if tok_len > 0 {
            let tok = &src[p..p + tok_len];
            let emit: &[u8] = if tok_len >= 19 && starts_ci(tok, b"sprop-max-don-diff=") {
                b"sprop-max-don-diff=0"
            } else {
                tok
            };
            if !dst.is_empty() && dst.len() + 1 < dst_cap {
                dst.push(b';');
            }
            let avail = (dst_cap - 1).saturating_sub(dst.len());
            dst.extend_from_slice(&emit[..emit.len().min(avail)]);
        }
        match semi {
            None => break,
            Some(s) => p = s + 1,
        }
    }
    dst
}

/// `a=candidate:` lines for every non-empty host address.
fn put_candidates(o: &mut Out, host_ips: &[&str], port: u16) {
    for (c, ip) in host_ips.iter().enumerate() {
        let ip = until_nul(ip.as_bytes());
        if ip.is_empty() {
            continue;
        }
        let prio = 2_122_260_223u32.wrapping_sub((c as u32).wrapping_mul(256));
        o.s(b"a=candidate:")
            .n(c + 1)
            .s(b" 1 udp ")
            .n(prio)
            .s(b" ")
            .s(ip)
            .s(b" ")
            .n(port)
            .s(b" typ host generation 0\r\n");
    }
}

/// ICE, DTLS and mid attributes shared by every accepted m-section.
struct Transport<'a> {
    ufrag: &'a [u8],
    pwd: &'a [u8],
    fingerprint: &'a [u8],
    setup: &'a [u8],
}

impl Transport<'_> {
    fn put(&self, o: &mut Out, mid: &[u8]) {
        o.s(b"a=ice-ufrag:")
            .s(self.ufrag)
            .s(b"\r\na=ice-pwd:")
            .s(self.pwd)
            .s(b"\r\na=ice-options:trickle\r\na=fingerprint:sha-256 ")
            .s(self.fingerprint)
            .s(b"\r\na=setup:")
            .s(self.setup)
            .s(b"\r\na=mid:")
            .s(mid)
            .s(b"\r\n");
    }
}

/// Writes the SDP answer for `params.offer`; fails if it needs `out_cap` bytes or more,
/// so the answer always leaves one byte of the capacity free.
pub fn sdp_generate_answer(
    params: &SdpAnswerParams<'_>,
    out_cap: usize,
) -> Result<Vec<u8>, SdpError> {
    if out_cap < ANSWER_MIN_CAP || params.host_ips.is_empty() {
        return Err(SdpError::InvalidArgument);
    }

    let offer = params.offer;
    let primary_ip = until_nul(params.host_ips[0].as_bytes());
    let addr_type: &[u8] = if is_ipv6_literal(primary_ip) {
        b"IP6"
    } else {
        b"IP4"
    };
    let tr = Transport {
        ufrag: until_nul(params.local_ufrag.as_bytes()),
        pwd: until_nul(params.local_pwd.as_bytes()),
        fingerprint: until_nul(params.local_fingerprint.as_bytes()),
        setup: if params.local_is_dtls_server {
            b"passive"
        } else {
            b"active"
        },
    };
    let answer_port: u16 = if params.local_port != 0 {
        params.local_port
    } else {
        9
    };
    let use_rtx = offer.rtx_pt > 0 && params.rtx_ssrc != 0;
    let audio_idx = offer.audio_mline_idx.filter(|&i| i < offer.msections.len());
    let audio_is_inactive_offer = audio_idx.is_some_and(|i| {
        matches!(
            offer.msections[i].direction,
            SdpDirection::Inactive | SdpDirection::Sendonly
        )
    });
    let accept_audio = params.accept_audio
        && offer.has_audio
        && offer.audio_pt > 0
        && params.audio_ssrc != 0
        && !audio_is_inactive_offer
        && offer.audio_mline_idx.is_some();
    let accept_app =
        params.accept_application && offer.has_application && offer.app_mline_idx.is_some();
    let vpt = if offer.video_pt != 0 {
        offer.video_pt
    } else {
        offer.h264_pt
    };
    let codec_name: &[u8] = if offer.video_codec == VideoCodec::H265 {
        b"H265/90000"
    } else {
        b"H264/90000"
    };
    let sdp_ver = params.sdp_version.max(2);
    let video_mid = until_nul(&offer.video_mid);
    let audio_mid = until_nul(&offer.audio_mid);
    let app_mid = until_nul(&offer.app_mid);

    // BUNDLE tags in the offer's a=group:BUNDLE order (RFC 8843 section 7.3.1), filtered to
    // accepted mids, then any accepted mid not listed there.
    let mut accepted: Vec<(&[u8], bool)> = Vec::new();
    for (i, ms) in offer.msections.iter().enumerate() {
        let mid: Option<&[u8]> = if Some(i) == offer.video_mline_idx {
            Some(video_mid)
        } else if Some(i) == offer.audio_mline_idx && (accept_audio || audio_is_inactive_offer) {
            Some(if audio_mid.is_empty() {
                until_nul(&ms.mid)
            } else {
                audio_mid
            })
        } else if Some(i) == offer.app_mline_idx && accept_app {
            Some(app_mid)
        } else {
            None
        };
        if let Some(mid) = mid {
            if !mid.is_empty() && accepted.len() < MAX_MSECTIONS {
                accepted.push((mid, false));
            }
        }
    }

    let mut bundle: Vec<u8> = Vec::new();
    for tag in &offer.bundle_mids {
        let tag = until_nul(tag);
        if let Some(entry) = accepted.iter_mut().find(|(m, e)| !*e && *m == tag) {
            entry.1 = true;
            if !bundle.is_empty() {
                bundle.push(b' ');
            }
            bundle.extend_from_slice(entry.0);
        }
    }
    for entry in accepted.iter_mut().filter(|(_, e)| !*e) {
        entry.1 = true;
        if !bundle.is_empty() {
            bundle.push(b' ');
        }
        bundle.extend_from_slice(entry.0);
    }
    if bundle.len() >= BUNDLE_CAP {
        return Err(SdpError::BufferTooSmall);
    }

    let mut o = Out(Vec::with_capacity(4096));
    o.s(b"v=0\r\no=- 4219847261 ")
        .n(sdp_ver)
        .s(b" IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE ")
        .s(if bundle.is_empty() {
            video_mid
        } else {
            &bundle
        })
        .s(b"\r\na=extmap-allow-mixed\r\na=msid-semantic: WMS desktop-video desktop-audio\r\n");

    let mut emitted_candidates = false;
    for (i, ms) in offer.msections.iter().enumerate() {
        if Some(i) == offer.video_mline_idx {
            let vdir: &[u8] = if matches!(
                ms.direction,
                SdpDirection::Inactive | SdpDirection::Sendonly
            ) {
                b"inactive"
            } else {
                b"sendonly"
            };
            o.s(b"m=video ")
                .n(answer_port)
                .s(b" UDP/TLS/RTP/SAVPF ")
                .n(vpt);
            if use_rtx {
                o.s(b" ").n(offer.rtx_pt);
            }
            o.s(b"\r\nc=IN ")
                .s(addr_type)
                .s(b" ")
                .s(primary_ip)
                .s(b"\r\na=rtcp:")
                .n(answer_port)
                .s(b" IN ")
                .s(addr_type)
                .s(b" ")
                .s(primary_ip)
                .s(b"\r\n");
            tr.put(&mut o, video_mid);
            o.s(b"a=")
                .s(vdir)
                .s(b"\r\na=msid:desktop-video screen\r\na=rtcp-mux\r\na=rtcp-rsize\r\na=rtpmap:")
                .n(vpt)
                .s(b" ")
                .s(codec_name)
                .s(b"\r\n");
            if offer.fb_ccm_fir {
                o.s(b"a=rtcp-fb:").n(vpt).s(b" ccm fir\r\n");
            }
            if offer.fb_nack_pli {
                o.s(b"a=rtcp-fb:").n(vpt).s(b" nack pli\r\n");
            }
            if offer.fb_nack && use_rtx {
                o.s(b"a=rtcp-fb:").n(vpt).s(b" nack\r\n");
            }
            if offer.fb_transport_cc {
                o.s(b"a=rtcp-fb:").n(vpt).s(b" transport-cc\r\n");
            }

            if offer.video_codec == VideoCodec::H264 {
                o.s(b"a=fmtp:")
                    .n(vpt)
                    .s(b" level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=")
                    .s(until_nul(&offer.h264_profile_level_id))
                    .s(b"\r\n");
            } else {
                let fmtp = until_nul(&offer.video_fmtp);
                if !fmtp.is_empty() {
                    let sanitized = sanitize_h265_fmtp(fmtp, SANITIZED_FMTP_CAP);
                    if !sanitized.is_empty() {
                        o.s(b"a=fmtp:").n(vpt).s(b" ").s(&sanitized).s(b"\r\n");
                    }
                }
            }

            let vssrc = params.video_ssrc;
            if use_rtx {
                let rssrc = params.rtx_ssrc;
                o.s(b"a=rtpmap:")
                    .n(offer.rtx_pt)
                    .s(b" rtx/90000\r\na=fmtp:")
                    .n(offer.rtx_pt)
                    .s(b" apt=")
                    .n(vpt)
                    .s(b"\r\na=ssrc-group:FID ")
                    .n(vssrc)
                    .s(b" ")
                    .n(rssrc)
                    .s(b"\r\n");
                for ssrc in [vssrc, rssrc] {
                    o.s(b"a=ssrc:")
                        .n(ssrc)
                        .s(b" cname:")
                        .s(SSRC_CNAME)
                        .s(b"\r\na=ssrc:")
                        .n(ssrc)
                        .s(b" msid:desktop-video screen\r\n");
                }
            } else {
                o.s(b"a=ssrc:")
                    .n(vssrc)
                    .s(b" cname:")
                    .s(SSRC_CNAME)
                    .s(b"\r\na=ssrc:")
                    .n(vssrc)
                    .s(b" msid:desktop-video screen\r\n");
            }

            if (1..=14).contains(&offer.playout_delay_ext_id) {
                o.s(b"a=extmap:")
                    .n(offer.playout_delay_ext_id)
                    .s(b" http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n");
            }
            if (1..=14).contains(&offer.twcc_ext_id) {
                o.s(b"a=extmap:").n(offer.twcc_ext_id).s(
                    b" http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n",
                );
            }
            if !emitted_candidates {
                emitted_candidates = true;
                // The video section advertises the raw local port, even when it is 0.
                put_candidates(&mut o, params.host_ips, params.local_port);
            }
            o.s(b"a=end-of-candidates\r\n");
        } else if Some(i) == offer.audio_mline_idx && accept_audio {
            let afmtp: &[u8] = if until_nul(&offer.audio_fmtp).is_empty() {
                b"minptime=10;useinbandfec=1"
            } else {
                until_nul(&offer.audio_fmtp)
            };
            o.s(b"m=audio ")
                .n(answer_port)
                .s(b" UDP/TLS/RTP/SAVPF ")
                .n(offer.audio_pt)
                .s(b"\r\nc=IN ")
                .s(addr_type)
                .s(b" ")
                .s(primary_ip)
                .s(b"\r\na=rtcp:")
                .n(answer_port)
                .s(b" IN ")
                .s(addr_type)
                .s(b" ")
                .s(primary_ip)
                .s(b"\r\n");
            tr.put(&mut o, audio_mid);
            o.s(b"a=sendonly\r\na=msid:desktop-audio system-audio\r\na=rtcp-mux\r\na=rtpmap:")
                .n(offer.audio_pt)
                .s(b" opus/48000/2\r\na=fmtp:")
                .n(offer.audio_pt)
                .s(b" ")
                .s(afmtp)
                .s(b"\r\na=ssrc:")
                .n(params.audio_ssrc)
                .s(b" cname:")
                .s(SSRC_CNAME)
                .s(b"\r\na=ssrc:")
                .n(params.audio_ssrc)
                .s(b" msid:desktop-audio system-audio\r\n");
            if !emitted_candidates {
                emitted_candidates = true;
                put_candidates(&mut o, params.host_ips, answer_port);
            }
            o.s(b"a=end-of-candidates\r\n");
        } else if Some(i) == offer.audio_mline_idx && audio_is_inactive_offer {
            let amid = if audio_mid.is_empty() {
                until_nul(&ms.mid)
            } else {
                audio_mid
            };
            let mut fmt_str = Out(Vec::new());
            if offer.audio_pt > 0 {
                fmt_str.n(offer.audio_pt);
            } else {
                fmt_str.s(until_nul(&ms.first_fmt));
                fmt_str.0.truncate(31);
            }
            o.s(b"m=audio ")
                .n(answer_port)
                .s(b" ")
                .s(until_nul(&ms.proto))
                .s(b" ")
                .s(&fmt_str.0)
                .s(b"\r\nc=IN ")
                .s(addr_type)
                .s(b" ")
                .s(primary_ip)
                .s(b"\r\na=rtcp:")
                .n(answer_port)
                .s(b" IN ")
                .s(addr_type)
                .s(b" ")
                .s(primary_ip)
                .s(b"\r\n");
            tr.put(&mut o, amid);
            o.s(b"a=inactive\r\na=rtcp-mux\r\n");
            if offer.audio_pt > 0 {
                o.s(b"a=rtpmap:").n(offer.audio_pt).s(b" opus/48000/2\r\n");
            }
            if !emitted_candidates {
                emitted_candidates = true;
                put_candidates(&mut o, params.host_ips, answer_port);
            }
            o.s(b"a=end-of-candidates\r\n");
        } else if Some(i) == offer.app_mline_idx && accept_app {
            let sport: u16 = if offer.sctp_port != 0 {
                offer.sctp_port
            } else {
                5000
            };
            o.s(b"m=application ")
                .n(answer_port)
                .s(b" UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN ")
                .s(addr_type)
                .s(b" ")
                .s(primary_ip)
                .s(b"\r\n");
            tr.put(&mut o, app_mid);
            o.s(b"a=sctp-port:")
                .n(sport)
                .s(b"\r\na=max-message-size:262144\r\n");
            if !emitted_candidates {
                emitted_candidates = true;
                put_candidates(&mut o, params.host_ips, answer_port);
            }
            o.s(b"a=end-of-candidates\r\n");
        } else {
            let fallback = i.to_string();
            let mid = if until_nul(&ms.mid).is_empty() {
                fallback.as_bytes()
            } else {
                until_nul(&ms.mid)
            };
            o.s(b"m=")
                .s(until_nul(&ms.kind))
                .s(b" 0 ")
                .s(until_nul(&ms.proto))
                .s(b" ")
                .s(until_nul(&ms.first_fmt))
                .s(b"\r\nc=IN IP4 0.0.0.0\r\na=mid:")
                .s(mid)
                .s(b"\r\na=inactive\r\n");
        }
    }

    // The answer must be shorter than the capacity; only the final length matters.
    if o.0.len() >= out_cap {
        return Err(SdpError::BufferTooSmall);
    }
    Ok(o.0)
}
