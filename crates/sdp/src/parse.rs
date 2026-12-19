//! SDP offer parser.

use crate::text::{
    bounded, eq_ci, is_blank, is_ipv4_literal, is_ipv6_literal, parse_int, parse_unsigned,
    starts_ci, until_nul, Scan,
};
use crate::{
    CodecChoice, SdpCandidate, SdpDirection, SdpError, SdpMsection, SdpOffer, SetupRole,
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
    names_h264: bool,
    names_h265: bool,
    names_red: bool,
    names_ulpfec: bool,
    is_repair: bool,
    pt: u8,
    repair_apt: i32,
    packet_mode: i32,
    h265_profile: i32,
    h265_level: i32,
    h265_max_receive_level: i32,
    profile_and_level: Vec<u8>,
    raw_format_params: Vec<u8>,
    feedback_nack: bool,
    feedback_nack_pli: bool,
    feedback_ccm_fir: bool,
    feedback_transport_cc: bool,
}

impl PtEntry {
    fn new(repair_apt: i32) -> Self {
        PtEntry {
            names_h264: false,
            names_h265: false,
            names_red: false,
            names_ulpfec: false,
            is_repair: false,
            pt: 0,
            repair_apt,
            packet_mode: 0,
            h265_profile: 0,
            h265_level: 0,
            h265_max_receive_level: 0,
            profile_and_level: Vec::new(),
            raw_format_params: Vec::new(),
            feedback_nack: false,
            feedback_nack_pli: false,
            feedback_ccm_fir: false,
            feedback_transport_cc: false,
        }
    }
}

fn rank_h264(e: &PtEntry) -> i32 {
    let pli = &e.profile_and_level;
    let mut score = 0;
    if e.packet_mode == 1 {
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

fn rank_h265(e: &PtEntry) -> i32 {
    let mut score = 100;
    if e.h265_profile == 1 {
        score += 500;
    } else if e.h265_profile == 0 {
        score += 200;
    }
    let level = if e.h265_max_receive_level > 0 {
        e.h265_max_receive_level
    } else {
        e.h265_level
    };
    if level > 0 {
        score += level;
    }
    score
}

fn positive_u8(s: &[u8]) -> i32 {
    let mut len = s.len();
    while len > 0 && is_blank(s[len - 1]) {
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

fn read_format_params(params: &[u8], entry: &mut PtEntry) {
    entry.raw_format_params = bounded(params, FMTP_CAP);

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
        let token_len = semi.map_or(n - p, |s| s - p);
        let tok = &params[p..p + token_len];
        let rest = &params[p..];
        if token_len > 19 && starts_ci(tok, b"packetization-mode=") {
            entry.packet_mode = parse_int(&rest[19..]);
        } else if token_len > 17 && starts_ci(tok, b"profile-level-id=") {
            let mut value_len = token_len - 17;
            while value_len > 0 && is_blank(tok[17 + value_len - 1]) {
                value_len -= 1;
            }
            let mut v = bounded(&tok[17..17 + value_len], PROFILE_LEVEL_ID_CAP);
            v.make_ascii_lowercase();
            entry.profile_and_level = v;
        } else if token_len > 4 && starts_ci(tok, b"apt=") {
            let apt = parse_int(&rest[4..]);
            if (0..=127).contains(&apt) {
                entry.repair_apt = apt;
            }
        } else if token_len > 11 && starts_ci(tok, b"profile-id=") {
            entry.h265_profile = parse_int(&rest[11..]);
        } else if token_len > 9 && starts_ci(tok, b"level-id=") {
            let lvl = positive_u8(&tok[9..]);
            if lvl > 0 {
                entry.h265_level = lvl;
            }
        } else if token_len > 18 && starts_ci(tok, b"max-recv-level-id=") {
            let lvl = positive_u8(&tok[18..]);
            if lvl > 0 {
                entry.h265_max_receive_level = lvl;
            }
        }
        match semi {
            None => break,
            Some(s) => p = s + 1,
        }
    }
}

fn read_rtcp_feedback(fb: &[u8], entry: &mut PtEntry) {
    let mut i = 0;
    while i < fb.len() && (fb[i] == b' ' || fb[i] == b'\t') {
        i += 1;
    }
    let fb = &fb[i..];
    if eq_ci(fb, b"nack") {
        entry.feedback_nack = true;
    } else if eq_ci(fb, b"nack pli") {
        entry.feedback_nack_pli = true;
    } else if eq_ci(fb, b"ccm fir") {
        entry.feedback_ccm_fir = true;
    } else if eq_ci(fb, b"transport-cc") {
        entry.feedback_transport_cc = true;
    }
}

fn read_candidate(val: &[u8], out: &mut SdpOffer) {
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
        let _keyword = sc.string(15)?;
        let _kind = sc.string(31)?;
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

fn media_id_in_bundle(mid: &[u8], bundle_media_ids: &[Vec<u8>]) -> bool {
    !mid.is_empty() && bundle_media_ids.iter().any(|b| b.as_slice() == mid)
}

fn read_bundle_group(val: &[u8], bundle_media_ids: &mut Vec<Vec<u8>>) {
    let n = val.len();
    let mut p = 0;
    while p < n && bundle_media_ids.len() < MAX_MSECTIONS {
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
            bundle_media_ids.push(bounded(&val[start..p], MID_CAP));
        }
    }
}

fn read_direction(line: &[u8]) -> Option<SdpDirection> {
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
    let leading_format = sc.string(31)?;
    Some((kind, port, proto, leading_format))
}

/// Payload type and token of an `a=rtpmap:` value (`%u %63s`).
fn scan_rtpmap(rest: &[u8]) -> Option<(u32, &[u8])> {
    let mut sc = Scan::new(rest);
    let pt = sc.uint()?;
    let codec = sc.string(63)?;
    Some((pt, codec))
}

/// Parses an SDP offer, selecting H.264 when available.
pub fn parse_offer(sdp: &[u8]) -> Result<SdpOffer, SdpError> {
    parse_offer_preferring(sdp, None)
}

/// Parses an SDP offer; `preferred_codec` "H265"/"HEVC" (any case) selects H.265 when offered.
pub fn parse_offer_preferring(
    sdp: &[u8],
    preferred_codec: Option<&str>,
) -> Result<SdpOffer, SdpError> {
    let sdp = until_nul(sdp);
    let mut out = SdpOffer::default();
    let lines = split_lines(sdp);

    // Pass 1: BUNDLE tags, session default direction and m-section metadata.
    let mut session_direction = SdpDirection::Sendrecv;
    let mut cur: Option<usize> = None;
    for raw in &lines {
        let line = &raw[..raw.len().min(LINE_CAP - 1)];
        if line.starts_with(b"m=") {
            match scan_mline(&line[2..]) {
                Some((kind, port, proto, leading_format))
                    if out.msections.len() < MAX_MSECTIONS =>
                {
                    cur = Some(out.msections.len());
                    out.msections.push(SdpMsection {
                        kind: bounded(kind, KIND_CAP),
                        proto: bounded(proto, PROTO_CAP),
                        leading_format: bounded(leading_format, PROTO_CAP),
                        mid: Vec::new(),
                        port: port.min(65535) as u16,
                        bundled_only: false,
                        direction: session_direction,
                    });
                }
                _ => cur = None,
            }
        } else if let Some(idx) = cur {
            let ms = &mut out.msections[idx];
            if let Some(val) = line.strip_prefix(b"a=mid:") {
                ms.mid = bounded(val, MID_CAP);
            } else if line == b"a=bundle-only" {
                ms.bundled_only = true;
            } else if let Some(d) = read_direction(line) {
                ms.direction = d;
            }
        } else if let Some(val) = line.strip_prefix(b"a=group:BUNDLE ") {
            read_bundle_group(val, &mut out.bundle_media_ids);
        } else if let Some(d) = read_direction(line) {
            session_direction = d;
        }
    }

    // Active m-sections (RFC 8843 section 7.2: port 0 with a=bundle-only in the BUNDLE group is active).
    for (i, ms) in out.msections.iter().enumerate() {
        let is_live =
            ms.port > 0 || (ms.bundled_only && media_id_in_bundle(&ms.mid, &out.bundle_media_ids));
        if !is_live {
            continue;
        }
        if ms.kind == b"video" && out.video_section_index.is_none() {
            out.video_section_index = Some(i);
            out.offers_video = true;
            out.video_media_id = bounded(&ms.mid, MID_CAP);
        } else if ms.kind == b"audio" && out.audio_section_index.is_none() {
            out.audio_section_index = Some(i);
            out.audio_media_id = bounded(&ms.mid, MID_CAP);
        } else if ms.kind == b"application"
            && out.app_section_index.is_none()
            && eq_ci(&ms.proto, b"UDP/DTLS/SCTP")
            && eq_ci(&ms.leading_format, b"webrtc-datachannel")
        {
            out.app_section_index = Some(i);
            out.offers_data_channel = true;
            out.association_port = 5000;
            out.message_size_limit = 65536;
            out.app_media_id = bounded(&ms.mid, MID_CAP);
        }
    }

    let mut payload_type_table: Vec<PtEntry> = vec![PtEntry::new(-1); 128];
    let mut wildcard_feedback = PtEntry::new(0);
    let mut audio_opus_payload_type: Option<usize> = None;
    let mut audio_format_params_table: Vec<Vec<u8>> = vec![Vec::new(); 128];

    // Pass 2: session/transport attributes and the selected m-sections' attributes.
    let mut section_cursor = 0usize;
    let mut cur: Option<usize> = None;
    let (mut in_video, mut in_audio, mut in_app) = (false, false, false);

    for raw in &lines {
        let len = raw.len();
        let line = &raw[..len.min(LINE_CAP - 1)];

        if line.starts_with(b"m=") {
            if section_cursor < out.msections.len() && scan_mline(&line[2..]).is_some() {
                cur = Some(section_cursor);
                section_cursor += 1;
                in_video = cur == out.video_section_index;
                in_audio = cur == out.audio_section_index;
                in_app = cur == out.app_section_index;
            } else {
                cur = None;
                in_video = false;
                in_audio = false;
                in_app = false;
            }
        } else if line.starts_with(b"a=ice-ufrag:") {
            if out.far_user.is_empty() || in_video {
                let value_len = len - 12;
                if value_len == 0 || value_len > ICE_CRED_MAX {
                    return Err(SdpError::InvalidOffer);
                }
                out.far_user = bounded(&raw[12..], UFRAG_CAP);
            }
        } else if line.starts_with(b"a=ice-pwd:") {
            if out.far_secret.is_empty() || in_video {
                let value_len = len - 10;
                if value_len == 0 || value_len > ICE_CRED_MAX {
                    return Err(SdpError::InvalidOffer);
                }
                out.far_secret = bounded(&raw[10..], PWD_CAP);
            }
        } else if line.starts_with(b"a=fingerprint:sha-256 ")
            || line.starts_with(b"a=fingerprint:SHA-256 ")
        {
            if out.far_cert_digest.is_empty() || in_video {
                let mut fp = bounded(&line[22..], FINGERPRINT_CAP);
                fp.make_ascii_uppercase();
                out.far_cert_digest = fp;
            }
        } else if let Some(val) = line.strip_prefix(b"a=setup:") {
            if cur.is_none() || in_video {
                out.far_setup = if eq_ci(val, b"active") {
                    SetupRole::Active
                } else if eq_ci(val, b"passive") {
                    SetupRole::Passive
                } else {
                    SetupRole::Actpass
                };
            }
        } else if let Some(val) = line.strip_prefix(b"a=candidate:") {
            read_candidate(val, &mut out);
        } else if in_audio {
            if let Some(val) = line.strip_prefix(b"a=rtpmap:") {
                if let Some((pt, codec)) = scan_rtpmap(val) {
                    if pt <= 127
                        && eq_ci(codec, b"opus/48000/2")
                        && audio_opus_payload_type.is_none()
                    {
                        audio_opus_payload_type = Some(pt as usize);
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=fmtp:") {
                if let Some(sp) = find(val, 0, b' ') {
                    if let Some(pt) = Scan::new(val).uint() {
                        if pt <= 127 {
                            audio_format_params_table[pt as usize] =
                                bounded(&val[sp + 1..], FMTP_CAP);
                        }
                    }
                }
            }
        } else if in_app {
            if let Some(val) = line.strip_prefix(b"a=sctp-port:") {
                if let Some(sport) = Scan::new(val).uint() {
                    if sport > 0 && sport <= 65535 {
                        out.association_port = sport as u16;
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=max-message-size:") {
                let (mms, end) = parse_unsigned(val, 10);
                if end != 0 && end == val.len() {
                    out.message_size_limit = if mms == 0 || mms > u64::from(SCTP_MAX_MSG_SIZE) {
                        SCTP_MAX_MSG_SIZE
                    } else {
                        mms as u32
                    };
                }
            }
        } else if in_video {
            if line == b"a=rtcp-mux" {
                out.muxed_rtcp = true;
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
                                out.playout_ext = id as u8;
                            } else if uri == TWCC_URI {
                                out.transport_cc_ext = id as u8;
                            }
                        }
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=rtpmap:") {
                if let Some((pt, codec)) = scan_rtpmap(val) {
                    if pt <= 127 {
                        let e = &mut payload_type_table[pt as usize];
                        if eq_ci(codec, b"H264/90000") {
                            e.names_h264 = true;
                            e.pt = pt as u8;
                        } else if eq_ci(codec, b"H265/90000") || eq_ci(codec, b"HEVC/90000") {
                            e.names_h265 = true;
                            e.pt = pt as u8;
                        } else if eq_ci(codec, b"rtx/90000") {
                            e.is_repair = true;
                            e.pt = pt as u8;
                        } else if eq_ci(codec, b"red/90000") {
                            e.names_red = true;
                            e.pt = pt as u8;
                        } else if eq_ci(codec, b"ulpfec/90000") {
                            e.names_ulpfec = true;
                            e.pt = pt as u8;
                        }
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=fmtp:") {
                if let Some(sp) = find(val, 0, b' ') {
                    if let Some(pt) = Scan::new(val).uint() {
                        if pt <= 127 {
                            let e = &mut payload_type_table[pt as usize];
                            e.pt = pt as u8;
                            read_format_params(&val[sp + 1..], e);
                        }
                    }
                }
            } else if let Some(val) = line.strip_prefix(b"a=rtcp-fb:") {
                if let Some(sp) = find(val, 0, b' ') {
                    if val[0] == b'*' && sp == 1 {
                        read_rtcp_feedback(&val[sp + 1..], &mut wildcard_feedback);
                    } else if let Some(pt) = Scan::new(val).uint() {
                        if pt <= 127 {
                            let e = &mut payload_type_table[pt as usize];
                            e.pt = pt as u8;
                            read_rtcp_feedback(&val[sp + 1..], e);
                        }
                    }
                }
            }
        }
    }

    if !out.offers_video
        || out.far_user.is_empty()
        || out.far_secret.is_empty()
        || out.far_cert_digest.is_empty()
    {
        return Err(SdpError::InvalidOffer);
    }

    // Best H.264 (packetization-mode=1) and best H.265 payload types; ties keep the lowest.
    let mut best_h264: Option<(usize, i32)> = None;
    let mut best_h265: Option<(usize, i32)> = None;
    for (pt, e) in payload_type_table.iter().enumerate() {
        if e.names_h264 && e.packet_mode == 1 {
            let s = rank_h264(e);
            if best_h264.is_none_or(|(_, b)| s > b) {
                best_h264 = Some((pt, s));
            }
        }
        if e.names_h265 {
            let s = rank_h265(e);
            if best_h265.is_none_or(|(_, b)| s > b) {
                best_h265 = Some((pt, s));
            }
        }
    }

    let prefer_h265 = preferred_codec
        .map(|c| until_nul(c.as_bytes()))
        .is_some_and(|c| eq_ci(c, b"H265") || eq_ci(c, b"HEVC"));

    let chosen_payload_type = match (prefer_h265, best_h264, best_h265) {
        (true, _, Some((pt, _))) => {
            out.chosen_codec = CodecChoice::H265;
            pt
        }
        (_, Some((pt, _)), _) => {
            out.chosen_codec = CodecChoice::H264;
            pt
        }
        (_, None, Some((pt, _))) => {
            out.chosen_codec = CodecChoice::H265;
            pt
        }
        _ => return Err(SdpError::InvalidOffer),
    };

    let sel = &payload_type_table[chosen_payload_type];
    out.video_payload_type = sel.pt;
    out.feedback_nack = sel.feedback_nack || wildcard_feedback.feedback_nack;
    out.feedback_nack_pli = sel.feedback_nack_pli || wildcard_feedback.feedback_nack_pli;
    out.feedback_ccm_fir = sel.feedback_ccm_fir || wildcard_feedback.feedback_ccm_fir;
    out.feedback_transport_cc =
        sel.feedback_transport_cc || wildcard_feedback.feedback_transport_cc;
    out.video_format_params = bounded(&sel.raw_format_params, FMTP_CAP);

    if out.chosen_codec == CodecChoice::H264 {
        out.h264_payload_type = sel.pt;
        out.h264_packet_mode = sel.packet_mode;
        out.h264_profile_level = if sel.profile_and_level.is_empty() {
            b"42e01f".to_vec()
        } else {
            bounded(&sel.profile_and_level, PROFILE_LEVEL_ID_CAP)
        };
    }

    // RTX payload type whose apt is the chosen payload type.
    if let Some(pt) = payload_type_table
        .iter()
        .position(|e| e.is_repair && e.repair_apt == chosen_payload_type as i32)
    {
        out.repair_payload_type = pt as u8;
    }

    // RED and ULPFEC (lowest offered of each) and the RTX payload type repairing RED.
    if let Some(red) = payload_type_table.iter().position(|e| e.names_red) {
        out.red_payload_type = red as u8;
        if let Some(pt) = payload_type_table
            .iter()
            .position(|e| e.is_repair && e.repair_apt == red as i32)
        {
            out.red_repair_payload_type = pt as u8;
        }
    }
    if let Some(fec) = payload_type_table.iter().position(|e| e.names_ulpfec) {
        out.ulpfec_payload_type = fec as u8;
    }

    if out.video_media_id.is_empty() {
        out.video_media_id = b"0".to_vec();
    }

    if let Some(aidx) = out.audio_section_index {
        if out.audio_media_id.is_empty() {
            out.audio_media_id = b"1".to_vec();
        }
        if let Some(opus) = audio_opus_payload_type {
            out.audio_payload_type = opus as u8;
            if !audio_format_params_table[opus].is_empty() {
                out.audio_format_params = bounded(&audio_format_params_table[opus], FMTP_CAP);
                let f = &out.audio_format_params;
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
                        out.stereo_audio = true;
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
                out.offers_audio = true;
            }
        }
    }

    if out.offers_data_channel && out.app_media_id.is_empty() {
        out.app_media_id = b"2".to_vec();
    }

    Ok(out)
}
