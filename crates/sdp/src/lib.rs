//! SDP offer parser and answer generator for a send-only WebRTC media host.
//!
//! Parsing is byte-oriented ASCII and independent of any locale. Text fields of the
//! parsed offer are byte strings with fixed length limits: a field with capacity `N`
//! (the `*_CAP` constants) keeps at most `N - 1` bytes.
#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]

mod answer;
mod parse;
mod text;

pub use answer::write_answer;
pub use parse::{parse_offer, parse_offer_preferring};

/// Most remote ICE candidates kept from an offer.
pub const MAX_CANDIDATES: usize = 16;
/// Most m-sections kept from an offer (also the most BUNDLE tags).
pub const MAX_MSECTIONS: usize = 8;
/// Largest SCTP message size; also the clamp for a peer's `a=max-message-size`.
pub const SCTP_MAX_MSG_SIZE: u32 = 262_144;
/// Smallest output capacity `write_answer` accepts.
pub const ANSWER_MIN_CAP: usize = 256;

/// Byte capacity of `SdpOffer::far_user`.
pub const UFRAG_CAP: usize = 257;
/// Byte capacity of `SdpOffer::far_secret`.
pub const PWD_CAP: usize = 257;
/// Byte capacity of `SdpOffer::far_cert_digest`.
pub const FINGERPRINT_CAP: usize = 128;
/// Byte capacity of every mid field.
pub const MID_CAP: usize = 32;
/// Byte capacity of `SdpOffer::h264_profile_level`.
pub const PROFILE_LEVEL_ID_CAP: usize = 16;
/// Byte capacity of `SdpOffer::video_format_params` and `audio_format_params`.
pub const FMTP_CAP: usize = 128;
/// Byte capacity of `SdpCandidate::ip`.
pub const CANDIDATE_IP_CAP: usize = 64;
/// Byte capacity of `SdpMsection::kind`.
pub const KIND_CAP: usize = 16;
/// Byte capacity of `SdpMsection::proto` and `leading_format`.
pub const PROTO_CAP: usize = 32;

/// Failure of a parse or answer call; `code()` gives its numeric code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdpError {
    /// Bad arguments (answer capacity below 256 or no host address); code -1.
    InvalidArgument,
    /// The offer is unusable (no video, no credentials, no fingerprint, no codec, bad ICE credential length); code -2.
    InvalidOffer,
    /// The answer (or its BUNDLE tag list) does not fit the given capacity; code -1.
    BufferTooSmall,
}

impl SdpError {
    /// Numeric code of this failure.
    pub fn code(self) -> i32 {
        match self {
            SdpError::InvalidArgument | SdpError::BufferTooSmall => -1,
            SdpError::InvalidOffer => -2,
        }
    }
}

impl std::fmt::Display for SdpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            SdpError::InvalidArgument => "invalid argument",
            SdpError::InvalidOffer => "invalid SDP offer",
            SdpError::BufferTooSmall => "SDP answer does not fit",
        };
        f.write_str(s)
    }
}

impl std::error::Error for SdpError {}

/// Negotiated video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodecChoice {
    /// H.264 (value 0).
    #[default]
    H264 = 0,
    /// H.265 / HEVC (value 1).
    H265 = 1,
}

/// DTLS role the remote announced with `a=setup:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetupRole {
    /// `actpass` or anything unrecognised (value 0).
    #[default]
    Actpass = 0,
    /// `active` (value 1).
    Active = 1,
    /// `passive` (value 2).
    Passive = 2,
}

/// Media direction attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SdpDirection {
    /// `a=sendrecv` (value 0, the default).
    #[default]
    Sendrecv = 0,
    /// `a=recvonly` (value 1).
    Recvonly = 1,
    /// `a=sendonly` (value 2).
    Sendonly = 2,
    /// `a=inactive` (value 3).
    Inactive = 3,
}

/// Remote UDP host candidate taken from an `a=candidate:` line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SdpCandidate {
    /// Textual IPv4 or IPv6 address, as written in the offer.
    pub ip: Vec<u8>,
    /// UDP port (1..=65535).
    pub port: u16,
}

/// One m-section of the offer, in offer order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SdpMsection {
    /// Media kind: "video", "audio", "application" or other.
    pub kind: Vec<u8>,
    /// Transport protocol token, e.g. "UDP/TLS/RTP/SAVPF".
    pub proto: Vec<u8>,
    /// First format token, echoed in rejected m-lines.
    pub leading_format: Vec<u8>,
    /// `a=mid:` value, empty if absent.
    pub mid: Vec<u8>,
    /// Offered port, clamped to 65535 (0 if rejected or bundle-only).
    pub port: u16,
    /// True if `a=bundle-only` is present.
    pub bundled_only: bool,
    /// Direction of the section (session default when absent).
    pub direction: SdpDirection,
}

/// Parsed SDP offer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SdpOffer {
    /// Remote ICE username fragment (1..=256 bytes).
    pub far_user: Vec<u8>,
    /// Remote ICE password (1..=256 bytes).
    pub far_secret: Vec<u8>,
    /// Remote SHA-256 fingerprint, upper-cased ("AA:BB:...").
    pub far_cert_digest: Vec<u8>,
    /// Remote DTLS setup role.
    pub far_setup: SetupRole,

    /// True when an active video m-section was found.
    pub offers_video: bool,
    /// Mid of the video m-section ("0" if absent).
    pub video_media_id: Vec<u8>,
    /// Selected video codec.
    pub chosen_codec: CodecChoice,
    /// Selected video payload type.
    pub video_payload_type: u8,
    /// Equal to `video_payload_type` when the codec is H.264, else 0.
    pub h264_payload_type: u8,
    /// RTX payload type for `video_payload_type`, 0 if not offered.
    pub repair_payload_type: u8,
    /// RED (RFC 2198) payload type of the video m-section, 0 if not offered.
    pub red_payload_type: u8,
    /// ULPFEC (RFC 5109) payload type of the video m-section, 0 if not offered.
    pub ulpfec_payload_type: u8,
    /// RTX payload type whose `apt` is `red_payload_type`, 0 if not offered.
    pub red_repair_payload_type: u8,
    /// Lower-cased H.264 profile-level-id ("42e01f" if not offered).
    pub h264_profile_level: Vec<u8>,
    /// H.264 packetization-mode of the selected payload type.
    pub h264_packet_mode: i32,
    /// Raw fmtp parameters of the selected video payload type.
    pub video_format_params: Vec<u8>,

    /// True if the video m-section has `a=rtcp-mux`.
    pub muxed_rtcp: bool,
    /// Generic NACK feedback offered.
    pub feedback_nack: bool,
    /// PLI feedback offered.
    pub feedback_nack_pli: bool,
    /// FIR feedback offered.
    pub feedback_ccm_fir: bool,
    /// Transport-wide congestion control feedback offered.
    pub feedback_transport_cc: bool,
    /// Playout-delay header extension id (1..=14), 0 if absent.
    pub playout_ext: u8,
    /// Transport-wide CC header extension id (1..=14), 0 if absent.
    pub transport_cc_ext: u8,

    /// True when Opus audio can be sent (peer receives).
    pub offers_audio: bool,
    /// Mid of the audio m-section ("1" if absent).
    pub audio_media_id: Vec<u8>,
    /// Opus (opus/48000/2) payload type.
    pub audio_payload_type: u8,
    /// True if stereo=1 or sprop-stereo=1 was offered.
    pub stereo_audio: bool,
    /// Raw fmtp parameters of the Opus payload type.
    pub audio_format_params: Vec<u8>,

    /// True when a WebRTC data-channel m-section was found.
    pub offers_data_channel: bool,
    /// Mid of the application m-section ("2" if absent).
    pub app_media_id: Vec<u8>,
    /// Remote SCTP port (default 5000).
    pub association_port: u16,
    /// Remote maximum message size (default 65536).
    pub message_size_limit: u32,

    /// Index of the video m-section in `msections`.
    pub video_section_index: Option<usize>,
    /// Index of the audio m-section in `msections`.
    pub audio_section_index: Option<usize>,
    /// Index of the application m-section in `msections`.
    pub app_section_index: Option<usize>,

    /// All m-sections, at most `MAX_MSECTIONS`.
    pub msections: Vec<SdpMsection>,
    /// Tags of the session-level `a=group:BUNDLE`, at most `MAX_MSECTIONS`.
    pub bundle_media_ids: Vec<Vec<u8>>,
    /// Remote UDP candidates, at most `MAX_CANDIDATES`.
    pub candidates: Vec<SdpCandidate>,
}

/// Inputs of `write_answer`.
#[derive(Debug, Clone, Copy)]
pub struct SdpAnswerParams<'a> {
    /// Parsed offer to answer.
    pub offer: &'a SdpOffer,
    /// Local ICE username fragment.
    pub near_user: &'a str,
    /// Local ICE password.
    pub near_secret: &'a str,
    /// Local SHA-256 certificate fingerprint ("AA:BB:...").
    pub near_cert_digest: &'a str,
    /// True if the local side is the DTLS server (answers `a=setup:passive`).
    pub near_is_dtls_server: bool,
    /// SSRC of the video stream.
    pub video_source_id: u32,
    /// SSRC of the RTX stream, 0 for none.
    pub repair_source_id: u32,
    /// SSRC of the audio stream, 0 for none.
    pub audio_source_id: u32,
    /// Accept the audio m-section.
    pub with_audio: bool,
    /// Accept the data-channel m-section.
    pub accept_data_channel: bool,
    /// Session version of the `o=` line (values below 2 become 2).
    pub answer_version: u32,
    /// Local UDP port (0 writes 9 in m-lines).
    pub near_port: u16,
    /// Local host addresses; the first is the connection address, empty entries are skipped.
    pub host_addresses: &'a [&'a str],
    /// Answer RED and ULPFEC forward error correction when the offer allows it (see
    /// [`SdpAnswerParams::negotiates_fec`]).
    pub with_fec: bool,
}

impl SdpAnswerParams<'_> {
    /// True when the answer carries RED + ULPFEC: `with_fec` is set, the offer has distinct
    /// `red` and `ulpfec` payload types, and RTX is answered with an RTX type for RED and
    /// generic NACK. Lost FEC packets must be repairable: a receiver without picture ids
    /// (H.264, H.265) holds every later frame until the gap in sequence numbers is filled.
    pub fn negotiates_fec(&self) -> bool {
        let o = self.offer;
        let media_pt = if o.video_payload_type != 0 {
            o.video_payload_type
        } else {
            o.h264_payload_type
        };
        let types = [
            media_pt,
            o.repair_payload_type,
            o.red_payload_type,
            o.ulpfec_payload_type,
            o.red_repair_payload_type,
        ];
        let distinct = types
            .iter()
            .enumerate()
            .all(|(i, a)| types[i + 1..].iter().all(|b| a != b));
        self.with_fec
            && self.repair_source_id != 0
            && o.feedback_nack
            && distinct
            && types.iter().all(|&pt| (1..=127).contains(&pt))
    }
}
