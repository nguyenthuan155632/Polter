//! SDP offer parser.

use crate::text::{
    bounded, eq_ci, is_ipv4_literal, is_ipv6_literal, is_space, parse_int, parse_unsigned,
    starts_ci, until_nul, Scan,
};
use crate::{
    SdpCandidate, SdpDirection, SdpError, SdpMsection, SdpOffer, SetupRole, VideoCodec,
    CANDIDATE_IP_CAP, FINGERPRINT_CAP, FMTP_CAP, KIND_CAP, MAX_CANDIDATES, MAX_MSECTIONS, MID_CAP,
    PROFILE_LEVEL_ID_CAP, PROTO_CAP, PWD_CAP, SCTP_MAX_MSG_SIZE, UFRAG_CAP,
};

/// Capacity of the line buffer: longer lines are cut to 1023 bytes.
const LINE_CAP: usize = 1024;
/// Longest accepted ICE ufrag / password (RFC 8839 section 5.4).
const ICE_CRED_MAX: usize = 256;

const PLAYOUT_DELAY_URI: &[u8] = b"http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";
const TWCC_URI: &[u8] =
    b"http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01";

/// Per-payload-type facts collected from the video m-section.
#[derive(Clone)]
struct PtEntry {
    is_h264: bool,
    is_h265: bool,
    is_rtx: bool,
    pt: u8,
    rtx_apt: i32,
    packetization_mode: i32,
    h265_profile_id: i32,
    h265_level_id: i32,
    h265_max_recv_level_id: i32,
    profile_level_id: Vec<u8>,
    raw_fmtp: Vec<u8>,
    fb_nack: bool,
    fb_nack_pli: bool,
    fb_ccm_fir: bool,
    fb_transport_cc: bool,
}

impl PtEntry {
    fn new(rtx_apt: i32) -> Self {
        PtEntry {
            is_h264: false,
            is_h265: false,
            is_rtx: false,
            pt: 0,
            rtx_apt,
            packetization_mode: 0,
            h265_profile_id: 0,
            h265_level_id: 0,
            h265_max_recv_level_id: 0,
            profile_level_id: Vec::new(),
            raw_fmtp: Vec::new(),
            fb_nack: false,
            fb_nack_pli: false,
            fb_ccm_fir: false,
            fb_transport_cc: false,
        }
    }
}

fn score_h264_entry(e: &PtEntry) -> i32 {
    let pli = &e.profile_level_id;
    let mut score = 0;
    if e.packetization_mode == 1 {
        score += 1000;
    }
    if starts_ci(pli, b"6400") || starts_ci(pli, b"640c") {
        score += 500;
    } else if starts_ci(pli, b"4d00") || starts_ci(pli, b"4d40") {
        score += 300;
    } else if starts_ci(pli, b"42e0") {
        score += 200;
    } else if !pli.is_empty() {
        score += 100;
    }
    if pli.len() == 6 {
        let (level, _) = parse_unsigned(&pli[4..], 16);
        score += (level as u32 & 0xFF) as i32;
    }
    score
}

fn score_h265_entry(e: &PtEntry) -> i32 {
    let mut score = 100;
    if e.h265_profile_id == 1 {
        score += 500;
    } else if e.h265_profile_id == 0 {
        score += 200;
    }
    let level = if e.h265_max_recv_level_id > 0 {
        e.h265_max_recv_level_id
    } else {
        e.h265_level_id
    };
    if level > 0 {
        score += level;
    }
    score
}

fn parse_positive_u8(s: &[u8]) -> i32 {
    let mut len = s.len();
    while len > 0 && is_space(s[len - 1]) {
        len -= 1;
    }
    if len == 0 {
        return 0;
    }
    let mut val: u32 = 0;
    for &c in &s[..len] {
        if !c.is_ascii_digit() {
            return 0;
        }
        val = val * 10 + u32::from(c - b'0');
        if val > 255 {
            return 0;
        }
    }
    val as i32
}

fn find(s: &[u8], from: usize, c: u8) -> Option<usize> {
    s[from..].iter().position(|&x| x == c).map(|o| from + o)
}

fn parse_fmtp_params(params: &[u8], entry: &mut PtEntry) {
    entry.raw_fmtp = bounded(params, FMTP_CAP);

    let n = params.len();
    let mut p = 0;
    while p < n {
        while p < n && (params[p] == b' ' || params[p] == b';') {
            p += 1;
        }
        if p >= n {
            break;
        }
        let semi = find(params, p, b';');
        let tok_len = semi.map_or(n - p, |s| s - p);
        let tok = &params[p..p + tok_len];
        let rest = &params[p..];
        if tok_len > 19 && starts_ci(tok, b"packetization-mode=") {
            entry.packetization_mode = parse_int(&rest[19..]);
        } else if tok_len > 17 && starts_ci(tok, b"profile-level-id=") {
            let mut val_len = tok_len - 17;
            while val_len > 0 && is_space(tok[17 + val_len - 1]) {
                val_len -= 1;
            }
            let mut v = bounded(&tok[17..17 + val_len], PROFILE_LEVEL_ID_CAP);
            v.make_ascii_lowercase();
            entry.profile_level_id = v;
        } else if tok_len > 4 && starts_ci(tok, b"apt=") {
            let apt = parse_int(&rest[4..]);
            if (0..=127).contains(&apt) {
                entry.rtx_apt = apt;
            }
        } else if tok_len > 11 && starts_ci(tok, b"profile-id=") {
            entry.h265_profile_id = parse_int(&rest[11..]);
        } else if tok_len > 9 && starts_ci(tok, b"level-id=") {
            let lvl = parse_positive_u8(&tok[9..]);
            if lvl > 0 {
                entry.h265_level_id = lvl;
            }
        } else if tok_len > 18 && starts_ci(tok, b"max-recv-level-id=") {
            let lvl = parse_positive_u8(&tok[18..]);
            if lvl > 0 {
                entry.h265_max_recv_level_id = lvl;
            }
        }
        match semi {
            None => break,
            Some(s) => p = s + 1,
        }
    }
}

fn parse_rtcp_fb(fb: &[u8], entry: &mut PtEntry) {
    let mut i = 0;
    while i < fb.len() && (fb[i] == b' ' || fb[i] == b'\t') {
        i += 1;
    }
    let fb = &fb[i..];
    if eq_ci(fb, b"nack") {
        entry.fb_nack = true;
    } else if eq_ci(fb, b"nack pli") {
        entry.fb_nack_pli = true;
    } else if eq_ci(fb, b"ccm fir") {
        entry.fb_ccm_fir = true;
    } else if eq_ci(fb, b"transport-cc") {
        entry.fb_transport_cc = true;
    }
}

fn parse_candidate_line(val: &[u8], out: &mut SdpOffer) {
    if out.candidates.len() >= MAX_CANDIDATES {
        return;
    }
    let mut sc = Scan::new(val);
    let fields = (|| {
        let _foundation = sc.string(63)?;
        let component = sc.uint()?;
        let transport = sc.string(15)?;
        let _priority = sc.uint()?;
        let ip = sc.string(63)?;
        let port = sc.uint()?;
        let _typ_kw = sc.string(15)?;
        let _cand_type = sc.string(31)?;
        Some((component, transport, ip, port))
    })();
    let Some((component, transport, ip, port)) = fields else {
        return;
    };
    if component != 1 || !eq_ci(transport, b"udp") || port == 0 || port > 65535 {
        return;
    }
    if !is_ipv4_literal(ip) && !is_ipv6_literal(ip) {
        return;
    }
    if out
        .candidates
        .iter()
        .any(|c| c.port == port as u16 && c.ip == ip)
    {
        return;
    }
    out.candidates.push(SdpCandidate {
        ip: bounded(ip, CANDIDATE_IP_CAP),
        port: port as u16,
    });
}

fn mid_in_bundle(mid: &[u8], bundle_mids: &[Vec<u8>]) -> bool {
    !mid.is_empty() && bundle_mids.iter().any(|b| b.as_slice() == mid)
}

fn parse_bundle_group(val: &[u8], bundle_mids: &mut Vec<Vec<u8>>) {
    let n = val.len();
    let mut p = 0;
    while p < n && bundle_mids.len() < MAX_MSECTIONS {
        while p < n && (val[p] == b' ' || val[p] == b'\t') {
            p += 1;
        }
        if p >= n {
            break;
        }
        let start = p;
        while p < n && val[p] != b' ' && val[p] != b'\t' {
            p += 1;
        }
        if p > start {
            bundle_mids.push(bounded(&val[start..p], MID_CAP));
        }
    }
}

fn parse_direction_attr(line: &[u8]) -> Option<SdpDirection> {
    match line {
        b"a=sendrecv" => Some(SdpDirection::Sendrecv),
        b"a=recvonly" => Some(SdpDirection::Recvonly),
        b"a=sendonly" => Some(SdpDirection::Sendonly),
        b"a=inactive" => Some(SdpDirection::Inactive),
        _ => None,
    }
}

/// Splits into lines at `\n`, each with trailing `\r`, space and tab removed.
fn split_lines(sdp: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut pos = 0;
    while pos < sdp.len() {
        let rest = &sdp[pos..];
        let eol = rest.iter().position(|&c| c == b'\n');
        let mut len = eol.unwrap_or(rest.len());
        while len > 0 && matches!(rest[len - 1], b'\r' | b' ' | b'\t') {
            len -= 1;
        }
        lines.push(&rest[..len]);
        match eol {
            None => break,
            Some(e) => pos += e + 1,
        }
    }
    lines
}

/// Kind, port, protocol and first format of an m-line.
type MLine<'a> = (&'a [u8], u32, &'a [u8], &'a [u8]);

/// The four leading tokens of an m-line (`%15s %u %31s %31s`), if all are present.
fn scan_mline(rest: &[u8]) -> Option<MLine<'_>> {
    let mut sc = Scan::new(rest);
    let kind = sc.string(15)?;
    let port = sc.uint()?;
    let proto = sc.string(31)?;
    let first_fmt = sc.string(31)?;
    Some((kind, port, proto, first_fmt))
}

/// Payload type and token of an `a=rtpmap:` value (`%u %63s`).
fn scan_rtpmap(rest: &[u8]) -> Option<(u32, &[u8])> {
    let mut sc = Scan::new(rest);
    let pt = sc.uint()?;
    let codec = sc.string(63)?;
    Some((pt, codec))
}

/// Parses an SDP offer, selecting H.264 when available.
pub fn sdp_parse_offer(sdp: &[u8]) -> Result<SdpOffer, SdpError> {
    sdp_parse_offer_ex(sdp, None)
}

/// Parses an SDP offer; `preferred_codec` "H265"/"HEVC" (any case) selects H.265 when offered.
pub fn sdp_parse_offer_ex(sdp: &[u8], preferred_codec: Option<&str>) -> Result<SdpOffer, SdpError> {
    let sdp = until_nul(sdp);
    let mut out = SdpOffer::default();
    let lines = split_lines(sdp);

    // Pass 1: BUNDLE tags, session default direction and m-section metadata.
    let mut session_dir = SdpDirection::Sendrecv;
    let mut cur: Option<usize> = None;
    for raw in &lines {
        let line = &raw[..raw.len().min(LINE_CAP - 1)];
        if line.starts_with(b"m=") {
            match scan_mline(&line[2..]) {
                Some((kind, port, proto, first_fmt)) if out.msections.len() < MAX_MSECTIONS => {
                    cur = Some(out.msections.len());
                    out.msections.push(SdpMsection {
                        kind: bounded(kind, KIND_CAP),
                        proto: bounded(proto, PROTO_CAP),
                        first_fmt: bounded(first_fmt, PROTO_CAP),
                        mid: Vec::new(),
                        port: port.min(65535) as u16,
                        bundle_only: false,
                        direction: session_dir,
                    });
                }
                _ => cur = None,
            }
        } else if let Some(idx) = cur {
            let ms = &mut out.msections[idx];
            if let Some(val) = line.strip_prefix(b"a=mid:") {
                ms.mid = bounded(val, MID_CAP);
            } else if line == b"a=bundle-only" {
                ms.bundle_only = true;
            } else if let Some(d) = parse_direction_attr(line) {
                ms.direction = d;
            }
        } else if let Some(val) = line.strip_prefix(b"a=group:BUNDLE ") {
            parse_bundle_group(val, &mut out.bundle_mids);
        } else if let Some(d) = parse_direction_attr(line) {
            session_dir = d;
        }
    }

    // Active m-sections (RFC 8843 section 7.2: port 0 with a=bundle-only in the BUNDLE group is active).
    for (i, ms) in out.msections.iter().enumerate() {
        let is_active = ms.port > 0 || (ms.bundle_only && mid_in_bundle(&ms.mid, &out.bundle_mids));
        if !is_active {
            continue;
        }
        if ms.kind == b"video" && out.video_mline_idx.is_none() {
            out.video_mline_idx = Some(i);
            out.has_video = true;
            out.video_mid = bounded(&ms.mid, MID_CAP);
        } else if ms.kind == b"audio" && out.audio_mline_idx.is_none() {
            out.audio_mline_idx = Some(i);
            out.audio_mid = bounded(&ms.mid, MID_CAP);
        } else if ms.kind == b"application"
            && out.app_mline_idx.is_none()
            && eq_ci(&ms.proto, b"UDP/DTLS/SCTP")
            && eq_ci(&ms.first_fmt, b"webrtc-datachannel")
        {
            out.app_mline_idx = Some(i);
            out.has_application = true;
            out.sctp_port = 5000;
            out.max_message_size = 65536;
            out.app_mid = bounded(&ms.mid, MID_CAP);
        }
    }

    let mut pt_table: Vec<PtEntry> = vec![PtEntry::new(-1); 128];
    let mut wildcard_fb = PtEntry::new(0);
    let mut audio_opus_pt: Option<usize> = None;
    let mut audio_fmtp_table: Vec<Vec<u8>> = vec![Vec::new(); 128];

    // Pass 2: session/transport attributes and the selected m-sections' attributes.
    let mut m_cursor = 0usize;
    let mut cur: Option<usize> = None;
    let (mut in_video, mut in_audio, mut in_app) = (false, false, false);

    for raw in &lines {
        let len = raw.len();
        let line = &raw[..len.min(LINE_CAP - 1)];

        if line.starts_with(b"m=") {
            if m_cursor < out.msections.len() && scan_mline(&line[2..]).is_some() {
                cur = Some(m_cursor);
                m_cursor += 1;
                in_video = cur == out.video_mline_idx;
                in_audio = cur == out.audio_mline_idx;
                in_app = cur == out.app_mline_idx;
            } else {
                cur = None;
                in_video = false;
                in_audio = false;
                in_app = false;
            }
        } else if line.starts_with(b"a=ice-ufrag:") {
            if out.remote_ufrag.is_empty() || in_video {
                let val_len = len - 12;
                if val_len == 0 || val_len > ICE_CRED_MAX {
                    return Err(SdpError::InvalidOffer);
                }
                out.remote_ufrag = bounded(&raw[12..], UFRAG_CAP);
            }
        } else if line.starts_with(b"a=ice-pwd:") {
            if out.remote_pwd.is_empty() || in_video {
                let val_len = len - 10;
                if val_len == 0 || val_len > ICE_CRED_MAX {
                    return Err(SdpError::InvalidOffer);
                }
                out.remote_pwd = bounded(&raw[10..], PWD_CAP);
            }
        } else if line.starts_with(b"a=fingerprint:sha-256 ")
            || line.starts_with(b"a=fingerprint:SHA-256 ")
        {
            if out.remote_fingerprint.is_empty() || in_video {
                let mut fp = bounded(&line[22..], FINGERPRINT_CAP);
                fp.make_ascii_uppercase();
                out.remote_fingerprint = fp;
            }
        } else if let Some(val) = line.strip_prefix(b"a=setup:") {
            if cur.is_none() || in_video {
                out.remote_setup = if eq_ci(val, b"active") {
                    SetupRole::Active
                } else if eq_ci(val, b"passive") {
                    SetupRole::Passive
                } else {
                    SetupRole::Actpass
                };
            }
        } else if let Some(val) = line.strip_prefix(b"a=candidate:") {
            parse_candidate_line(val, &mut out);
        } else if in_audio {
            if let Some(val) = line.strip_prefix(b"a=rtpmap:") {
                if let Some((pt, codec)) = scan_rtpmap(val) {
                    if pt <= 127 && eq_ci(codec, b"opus/48000/2") && audio_opus_pt.is_none() {
                        audio_opus_pt = Some(pt as usize);
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=fmtp:") {
                if let Some(sp) = find(val, 0, b' ') {
                    if let Some(pt) = Scan::new(val).uint() {
                        if pt <= 127 {
                            audio_fmtp_table[pt as usize] = bounded(&val[sp + 1..], FMTP_CAP);
                        }
                    }
                }
            }
        } else if in_app {
            if let Some(val) = line.strip_prefix(b"a=sctp-port:") {
                if let Some(sport) = Scan::new(val).uint() {
                    if sport > 0 && sport <= 65535 {
                        out.sctp_port = sport as u16;
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=max-message-size:") {
                let (mms, end) = parse_unsigned(val, 10);
                if end != 0 && end == val.len() {
                    out.max_message_size = if mms == 0 || mms > u64::from(SCTP_MAX_MSG_SIZE) {
                        SCTP_MAX_MSG_SIZE
                    } else {
                        mms as u32
                    };
                }
            }
        } else if in_video {
            if line == b"a=rtcp-mux" {
                out.rtcp_mux = true;
            } else if let Some(val) = line.strip_prefix(b"a=extmap:") {
                let mut sc = Scan::new(val);
                if let Some(id_tok) = sc.string(31) {
                    if let Some(uri) = sc.string(127) {
                        let (id, end) = parse_unsigned(id_tok, 10);
                        if end != 0
                            && (end == id_tok.len() || id_tok[end] == b'/')
                            && (1..=14).contains(&id)
                        {
                            if uri == PLAYOUT_DELAY_URI {
                                out.playout_delay_ext_id = id as u8;
                            } else if uri == TWCC_URI {
                                out.twcc_ext_id = id as u8;
                            }
                        }
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=rtpmap:") {
                if let Some((pt, codec)) = scan_rtpmap(val) {
                    if pt <= 127 {
                        let e = &mut pt_table[pt as usize];
                        if eq_ci(codec, b"H264/90000") {
                            e.is_h264 = true;
                            e.pt = pt as u8;
                        } else if eq_ci(codec, b"H265/90000") || eq_ci(codec, b"HEVC/90000") {
                            e.is_h265 = true;
                            e.pt = pt as u8;
                        } else if eq_ci(codec, b"rtx/90000") {
                            e.is_rtx = true;
                            e.pt = pt as u8;
                        }
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=fmtp:") {
                if let Some(sp) = find(val, 0, b' ') {
                    if let Some(pt) = Scan::new(val).uint() {
                        if pt <= 127 {
                            let e = &mut pt_table[pt as usize];
                            e.pt = pt as u8;
                            parse_fmtp_params(&val[sp + 1..], e);
                        }
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=rtcp-fb:") {
                if let Some(sp) = find(val, 0, b' ') {
                    if val[0] == b'*' && sp == 1 {
                        parse_rtcp_fb(&val[sp + 1..], &mut wildcard_fb);
                    } else if let Some(pt) = Scan::new(val).uint() {
                        if pt <= 127 {
                            let e = &mut pt_table[pt as usize];
                            e.pt = pt as u8;
                            parse_rtcp_fb(&val[sp + 1..], e);
                        }
                    }
                }
            }
        }
    }

    if !out.has_video
        || out.remote_ufrag.is_empty()
        || out.remote_pwd.is_empty()
        || out.remote_fingerprint.is_empty()
    {
        return Err(SdpError::InvalidOffer);
    }

    // Best H.264 (packetization-mode=1) and best H.265 payload types; ties keep the lowest.
    let mut best_h264: Option<(usize, i32)> = None;
    let mut best_h265: Option<(usize, i32)> = None;
    for (pt, e) in pt_table.iter().enumerate() {
        if e.is_h264 && e.packetization_mode == 1 {
            let s = score_h264_entry(e);
            if best_h264.is_none_or(|(_, b)| s > b) {
                best_h264 = Some((pt, s));
            }
        }
        if e.is_h265 {
            let s = score_h265_entry(e);
            if best_h265.is_none_or(|(_, b)| s > b) {
                best_h265 = Some((pt, s));
            }
        }
    }

    let want_h265 = preferred_codec
        .map(|c| until_nul(c.as_bytes()))
        .is_some_and(|c| eq_ci(c, b"H265") || eq_ci(c, b"HEVC"));

    let chosen_pt = match (want_h265, best_h264, best_h265) {
        (true, _, Some((pt, _))) => {
            out.video_codec = VideoCodec::H265;
            pt
        }
        (_, Some((pt, _)), _) => {
            out.video_codec = VideoCodec::H264;
            pt
        }
        (_, None, Some((pt, _))) => {
            out.video_codec = VideoCodec::H265;
            pt
        }
        _ => return Err(SdpError::InvalidOffer),
    };

    let sel = &pt_table[chosen_pt];
    out.video_pt = sel.pt;
    out.fb_nack = sel.fb_nack || wildcard_fb.fb_nack;
    out.fb_nack_pli = sel.fb_nack_pli || wildcard_fb.fb_nack_pli;
    out.fb_ccm_fir = sel.fb_ccm_fir || wildcard_fb.fb_ccm_fir;
    out.fb_transport_cc = sel.fb_transport_cc || wildcard_fb.fb_transport_cc;
    out.video_fmtp = bounded(&sel.raw_fmtp, FMTP_CAP);

    if out.video_codec == VideoCodec::H264 {
        out.h264_pt = sel.pt;
        out.h264_packetization_mode = sel.packetization_mode;
        out.h264_profile_level_id = if sel.profile_level_id.is_empty() {
            b"42e01f".to_vec()
        } else {
            bounded(&sel.profile_level_id, PROFILE_LEVEL_ID_CAP)
        };
    }

    // RTX payload type whose apt is the chosen payload type.
    if let Some(pt) = pt_table
        .iter()
        .position(|e| e.is_rtx && e.rtx_apt == chosen_pt as i32)
    {
        out.rtx_pt = pt as u8;
    }

    if out.video_mid.is_empty() {
        out.video_mid = b"0".to_vec();
    }

    if let Some(aidx) = out.audio_mline_idx {
        if out.audio_mid.is_empty() {
            out.audio_mid = b"1".to_vec();
        }
        if let Some(opus) = audio_opus_pt {
            out.audio_pt = opus as u8;
            if !audio_fmtp_table[opus].is_empty() {
                out.audio_fmtp = bounded(&audio_fmtp_table[opus], FMTP_CAP);
                let f = &out.audio_fmtp;
                let mut i = 0;
                while i < f.len() {
                    while i < f.len() && (f[i] == b' ' || f[i] == b';') {
                        i += 1;
                    }
                    let semi = find(f, i, b';');
                    let tok = &f[i..semi.unwrap_or(f.len())];
                    if (tok.len() == 8 && eq_ci(tok, b"stereo=1"))
                        || (tok.len() == 14 && eq_ci(tok, b"sprop-stereo=1"))
                    {
                        out.audio_stereo = true;
                    }
                    match semi {
                        None => break,
                        Some(s) => i = s + 1,
                    }
                }
            }
            // Audio is sent only when the peer is willing to receive it.
            let adir = out.msections[aidx].direction;
            if adir == SdpDirection::Recvonly || adir == SdpDirection::Sendrecv {
                out.has_audio = true;
            }
        }
    }

    if out.has_application && out.app_mid.is_empty() {
        out.app_mid = b"2".to_vec();
    }

    Ok(out)
}
