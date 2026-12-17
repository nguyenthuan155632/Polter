//! The Media Foundation encoders of `polter-win-media` behind the shared backend interface:
//! the hardware encoder of the adapter that captured the frame, then the Microsoft software
//! H.264 encoder. A session opens on the first frame, on that frame's adapter, and opens again
//! when frames start coming from another adapter. Output becomes Annex B access units with
//! their parameter sets in front of every key frame.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use polter_win_media::annexb::{AccessUnitWriter, Codec as WinCodec};
use polter_win_media::encode::{
    self as wm, CodecProfile, EncoderBackend as WinBackend, H264Profile as WinH264, RawUnit,
};

use crate::limits::H264Profile;
use crate::linux::backend::{
    BackendError, BackendKind, Capabilities, Codec, EncodedUnit, EncoderBackend, OpenParams,
};
use crate::pixel::PixelBuffer;
use crate::win_profile::{even_size, win_profile, WinProfile};

/// Name of the hardware backend before a session reports its own.
pub(crate) const HARDWARE: &str = "Media Foundation (hardware)";
/// Name of the software backend, the last resort.
pub(crate) const SOFTWARE: &str = "Media Foundation (software)";
/// Why no encoder works when even the software one does not.
pub(crate) const MISSING: &str = "No video encoder: the Microsoft H.264 encoder of Media \
     Foundation did not open. Windows N and KN editions need the Media Feature Pack.";

/// Largest picture the encoders are offered (the H.264 software encoder stops at 4096 x 2304).
const MAX_WIDTH: u32 = 4096;
const MAX_HEIGHT: u32 = 2304;

/// Both backends, hardware first.
pub(crate) fn backends() -> Vec<BackendKind> {
    vec![
        BackendKind {
            name: HARDWARE,
            probe: probe_hardware,
            open: open_hardware,
        },
        BackendKind {
            name: SOFTWARE,
            probe: probe_software,
            open: open_software,
        },
    ]
}

fn probe_hardware() -> Result<Capabilities, String> {
    let h264 = wm::hardware_probe(false).is_some();
    let hevc = wm::hardware_probe(true).is_some();
    if !h264 && !hevc {
        return Err("No hardware video encoder passed a test encode.".into());
    }
    Ok(Capabilities {
        h264,
        hevc,
        max_width: MAX_WIDTH,
        max_height: MAX_HEIGHT,
    })
}

fn probe_software() -> Result<Capabilities, String> {
    static RESULT: OnceLock<Result<Capabilities, String>> = OnceLock::new();
    RESULT
        .get_or_init(|| {
            let kind = wm::software_kinds()
                .into_iter()
                .next()
                .ok_or_else(|| MISSING.to_string())?;
            let params = wm::OpenParams {
                width: 640,
                height: 360,
                fps: 30,
                bitrate_bps: 1_000_000,
                profile: CodecProfile::H264 {
                    profile: WinH264::High,
                    level_idc: 0,
                },
                adapter_luid: 0,
            };
            wm::probe(kind.open, params, Duration::from_secs(8))
                .map(|_| Capabilities {
                    h264: true,
                    hevc: false,
                    max_width: MAX_WIDTH,
                    max_height: MAX_HEIGHT,
                })
                .map_err(|e| format!("{MISSING} ({e})"))
        })
        .clone()
}

fn open_hardware(params: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
    open(params, true)
}

fn open_software(params: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
    if params.codec == Codec::Hevc {
        return Err(BackendError::Unsupported(
            "The software encoder only does H.264.".into(),
        ));
    }
    open(params, false)
}

fn open(params: &OpenParams, hardware: bool) -> Result<Box<dyn EncoderBackend>, BackendError> {
    let kinds = if hardware {
        wm::default_kinds()
    } else {
        wm::software_kinds()
    };
    let kind = kinds
        .into_iter()
        .next()
        .ok_or_else(|| BackendError::Unavailable(MISSING.into()))?;
    Ok(Box::new(MfBackend {
        open_fn: kind.open,
        params: *params,
        name: if hardware { HARDWARE } else { SOFTWARE }.to_string(),
        session: None,
        raw: Vec::new(),
        unit: Vec::new(),
    }))
}

/// An open session and what it was opened for.
struct Session {
    encoder: Box<dyn WinBackend>,
    adapter_luid: i64,
    writer: AccessUnitWriter,
}

struct MfBackend {
    open_fn: Arc<wm::backend::OpenFn>,
    params: OpenParams,
    name: String,
    session: Option<Session>,
    raw: Vec<RawUnit>,
    unit: Vec<u8>,
}

impl MfBackend {
    fn win_params(&self, adapter_luid: i64) -> wm::OpenParams {
        let (width, height) = even_size(self.params.width, self.params.height);
        let profile = match win_profile(self.params.profile) {
            WinProfile::Hevc(level_idc) => CodecProfile::Hevc { level_idc },
            WinProfile::H264(profile, level_idc) => CodecProfile::H264 {
                profile: match profile {
                    H264Profile::Baseline => WinH264::Baseline,
                    H264Profile::Main => WinH264::Main,
                    H264Profile::High => WinH264::High,
                },
                level_idc,
            },
        };
        // HEVC always comes out as HEVC, whatever profile the caller passed.
        let profile = match (self.params.codec, profile) {
            (Codec::Hevc, CodecProfile::H264 { .. }) => CodecProfile::Hevc { level_idc: 0 },
            (_, p) => p,
        };
        wm::OpenParams {
            width,
            height,
            fps: self.params.fps.max(1),
            bitrate_bps: self.params.bitrate_bps,
            profile,
            adapter_luid,
        }
    }

    /// The session for frames of `adapter_luid`, opened on first use or on an adapter change.
    fn session(&mut self, adapter_luid: i64) -> Result<&mut Session, BackendError> {
        let reopen = match &self.session {
            Some(s) => adapter_luid != 0 && s.adapter_luid != adapter_luid,
            None => true,
        };
        if reopen {
            self.session = None;
            let params = self.win_params(adapter_luid);
            let encoder = (self.open_fn)(&params).map_err(|e| match e {
                wm::BackendError::Unavailable(s) => BackendError::Unavailable(s),
                wm::BackendError::Failed(s) => BackendError::Failed(s),
            })?;
            let mut writer = AccessUnitWriter::new(match self.params.codec {
                Codec::H264 => WinCodec::H264,
                Codec::Hevc => WinCodec::Hevc,
            });
            if let Some(header) = encoder.sequence_header() {
                writer.learn(&header);
            }
            self.name = encoder.name();
            self.session = Some(Session {
                encoder,
                adapter_luid,
                writer,
            });
        }
        self.session
            .as_mut()
            .ok_or_else(|| BackendError::Failed("no encoder session".into()))
    }
}

impl EncoderBackend for MfBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn codec(&self) -> Codec {
        self.params.codec
    }

    fn encode(
        &mut self,
        frame: &PixelBuffer,
        force_idr: bool,
        out: &mut EncodedUnit,
    ) -> Result<bool, BackendError> {
        let fresh = self.session.is_none();
        let mut raw = std::mem::take(&mut self.raw);
        let mut unit = std::mem::take(&mut self.unit);
        raw.clear();
        let result = (|| {
            let session = self.session(frame.adapter_luid())?;
            let picture = frame.frame(crate::clock::monotonic_host_ns(), force_idr || fresh);
            session
                .encoder
                .encode(&picture, force_idr || fresh, &mut raw)
                .map_err(|e| BackendError::Failed(e.to_string()))?;
            let mut wrote = false;
            for r in &raw {
                let info = session.writer.write(&r.data, &mut unit);
                if !info.has_picture {
                    continue;
                }
                out.data.extend_from_slice(&unit);
                out.key_frame |= info.key;
                wrote = true;
            }
            Ok(wrote)
        })();
        self.raw = raw;
        self.unit = unit;
        result
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError> {
        self.params.bitrate_bps = bps;
        match &mut self.session {
            Some(s) => s
                .encoder
                .set_bitrate(bps)
                .map_err(|e| BackendError::Failed(e.to_string())),
            None => Ok(()),
        }
    }

    /// The Media Foundation sessions keep their frame rate; rate control follows the frame
    /// times, so the new rate only applies to the next session.
    fn set_fps(&mut self, fps: u32) -> Result<(), BackendError> {
        self.params.fps = fps.max(1);
        Ok(())
    }
}
