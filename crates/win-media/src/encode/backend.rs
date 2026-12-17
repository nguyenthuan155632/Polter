//! The interface of an encoder session and how sessions are opened.

use crate::annexb::Codec;
use crate::capture::Frame;

use super::profile::CodecProfile;

/// Everything needed to open a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenParams {
    /// Coded width (even).
    pub width: u32,
    /// Coded height (even).
    pub height: u32,
    /// Expected frame rate.
    pub fps: u32,
    /// Target bitrate, bits per second.
    pub bitrate_bps: u32,
    /// Codec, profile and level.
    pub profile: CodecProfile,
    /// Adapter to encode on (the capture adapter), 0 when unknown.
    pub adapter_luid: i64,
}

impl OpenParams {
    /// Codec of the session.
    pub fn codec(&self) -> Codec {
        if self.profile.is_hevc() {
            Codec::Hevc
        } else {
            Codec::H264
        }
    }
}

/// Why a session could not open or stopped working.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// Not available here (no such encoder, no adapter).
    Unavailable(String),
    /// A call failed.
    Failed(String),
}

impl core::fmt::Display for BackendError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            BackendError::Unavailable(s) => f.write_str(s),
            BackendError::Failed(s) => write!(f, "encoder failed: {s}"),
        }
    }
}

/// One output buffer of an encoder, before Annex B normalisation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawUnit {
    /// Bitstream bytes as the encoder wrote them.
    pub data: Vec<u8>,
    /// Capture time of the frame it encodes.
    pub timestamp_ns: i64,
}

/// An open encoder session. Used on one thread at a time.
pub trait EncoderBackend: Send {
    /// Name for logs and stats, for example the MFT's friendly name.
    fn name(&self) -> String;
    /// Whether it runs on the GPU.
    fn hardware(&self) -> bool;
    /// Parameter sets the encoder published outside the bitstream, if any.
    fn sequence_header(&self) -> Option<Vec<u8>> {
        None
    }
    /// Encodes a frame; output that is ready (for this or an earlier frame) is appended to
    /// `out`. Any error means the session is unusable.
    fn encode(
        &mut self,
        frame: &Frame,
        force_idr: bool,
        out: &mut Vec<RawUnit>,
    ) -> Result<(), BackendError>;
    /// Changes the target bitrate in place.
    fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError>;
}

/// Opens sessions of one kind.
pub type OpenFn =
    dyn Fn(&OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> + Send + Sync;
