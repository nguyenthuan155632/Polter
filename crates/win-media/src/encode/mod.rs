//! Video encoding with Media Foundation: the capture adapter's hardware encoder first, the
//! Microsoft software H.264 encoder as fallback, behind a supervisor that keeps the session
//! alive through encoder failures and hangs.

pub mod backend;
#[cfg(target_os = "windows")]
mod mft;
pub mod nv12;
pub mod profile;
pub mod supervisor;

#[cfg(target_os = "windows")]
use std::collections::HashMap;
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub use backend::{BackendError, EncoderBackend, OpenParams, RawUnit};
pub use profile::{CodecProfile, H264Profile};
pub use supervisor::{EncodedFrame, EncoderEvent, Kind, Supervisor};

use crate::annexb::{AccessUnitWriter, Codec};
use crate::capture::{CpuFrame, Frame, Pixels};
#[cfg(target_os = "windows")]
use mft::{Flavor, MftEncoder};

/// How long an encoder call may take before its session is abandoned.
pub const HANG_LIMIT: Duration = Duration::from_secs(3);

/// The hardware then software session kinds for a configuration.
#[cfg(target_os = "windows")]
pub fn default_kinds() -> Vec<Kind> {
    vec![
        Kind {
            label: "hardware MFT",
            open: Arc::new(|p: &OpenParams| {
                MftEncoder::open(Flavor::Hardware, p)
                    .map(|e| Box::new(e) as Box<dyn EncoderBackend>)
            }),
        },
        Kind {
            label: "software H.264 MFT",
            open: Arc::new(|p: &OpenParams| {
                MftEncoder::open(Flavor::Software, p)
                    .map(|e| Box::new(e) as Box<dyn EncoderBackend>)
            }),
        },
    ]
}

/// Software session kind only (for tests and machines without a usable GPU).
#[cfg(target_os = "windows")]
pub fn software_kinds() -> Vec<Kind> {
    vec![Kind {
        label: "software H.264 MFT",
        open: Arc::new(|p: &OpenParams| {
            MftEncoder::open(Flavor::Software, p).map(|e| Box::new(e) as Box<dyn EncoderBackend>)
        }),
    }]
}

/// A video encoder for one viewer stream.
pub struct VideoEncoder {
    inner: Supervisor,
}

impl VideoEncoder {
    /// Starts an encoder; output and status go to `sink` on the encoder thread.
    #[cfg(target_os = "windows")]
    pub fn start(params: OpenParams, sink: Box<dyn FnMut(EncoderEvent) + Send>) -> VideoEncoder {
        VideoEncoder {
            inner: Supervisor::start(params, default_kinds(), HANG_LIMIT, sink),
        }
    }

    /// Starts an encoder with a chosen list of session kinds and hang limit.
    pub fn with_kinds(
        params: OpenParams,
        kinds: Vec<Kind>,
        hang: Duration,
        sink: Box<dyn FnMut(EncoderEvent) + Send>,
    ) -> VideoEncoder {
        VideoEncoder {
            inner: Supervisor::start(params, kinds, hang, sink),
        }
    }

    /// Hands a frame over without waiting; a frame not yet started is replaced.
    pub fn submit(&self, frame: Frame) {
        self.inner.submit(frame);
    }

    /// Next frame is an IDR.
    pub fn request_key_frame(&self) {
        self.inner.request_key_frame();
    }

    /// Live bitrate change.
    pub fn set_bitrate(&self, bps: u32) {
        self.inner.set_bitrate(bps);
    }

    /// New size, rate, profile or adapter: reopens at the next frame.
    pub fn reconfigure(&self, params: OpenParams) {
        self.inner.reconfigure(params);
    }

    /// Stops the encoder.
    pub fn stop(self) {
        self.inner.stop();
    }
}

/// Result of the start-up check of an encoder kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    /// Encoder name.
    pub name: String,
    /// Adapter it ran on (0 for software).
    pub adapter_luid: i64,
    /// `profile-level-id` bytes (H.264) or profile and level (HEVC) of the produced SPS.
    pub sps_profile_level: Vec<u8>,
}

/// A synthetic frame with a moving pattern, for tests and probes.
pub fn test_frame(width: u32, height: u32, n: u32) -> Frame {
    let mut bytes = vec![0u8; (width * height * 4) as usize];
    for (i, px) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = i as u32 % width;
        let y = i as u32 / width;
        px.copy_from_slice(&[(x + n * 8) as u8, y as u8, ((x ^ y) + n) as u8, 0]);
    }
    Frame {
        display_id: 0,
        timestamp_ns: i64::from(n) * 33_333_333,
        key: n == 0,
        width,
        height,
        pixels: Pixels::Cpu(CpuFrame {
            width,
            height,
            stride: (width * 4) as usize,
            bytes: Arc::new(bytes),
        }),
    }
}

/// Opens a session and really encodes a few frames; succeeds when an IDR with parameter sets
/// comes out. Runs on its own thread with a time limit, so a broken driver cannot hang it.
pub fn probe(
    open: Arc<backend::OpenFn>,
    params: OpenParams,
    limit: Duration,
) -> Result<ProbeResult, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("encoder-probe".into())
        .spawn(move || {
            let r = (|| {
                let mut enc = open(&params).map_err(|e| e.to_string())?;
                let mut writer = AccessUnitWriter::new(params.codec());
                if let Some(h) = enc.sequence_header() {
                    writer.learn(&h);
                }
                let mut raw = Vec::new();
                let mut out = Vec::new();
                for n in 0..8 {
                    raw.clear();
                    enc.encode(
                        &test_frame(params.width, params.height, n),
                        n == 0,
                        &mut raw,
                    )
                    .map_err(|e| e.to_string())?;
                    for u in &raw {
                        let info = writer.write(&u.data, &mut out);
                        if info.key && writer.has_parameter_sets() {
                            let sps = writer.sps().unwrap_or_default();
                            let pl = match params.codec() {
                                Codec::H264 => {
                                    crate::annexb::h264_profile_level(sps).map(|b| b.to_vec())
                                }
                                Codec::Hevc => {
                                    crate::annexb::hevc_profile_level(sps).map(|(p, l)| vec![p, l])
                                }
                            };
                            return Ok(ProbeResult {
                                name: enc.name(),
                                adapter_luid: params.adapter_luid,
                                sps_profile_level: pl.unwrap_or_default(),
                            });
                        }
                    }
                }
                Err("no IDR with parameter sets after 8 frames".to_string())
            })();
            let _ = tx.send(r);
        });
    rx.recv_timeout(limit).unwrap_or_else(|_| {
        Err(format!(
            "encoder did not answer within {} ms",
            limit.as_millis()
        ))
    })
}

/// Checks once per codec (cached) whether a hardware encoder works on some adapter, by
/// encoding test frames. HEVC is only offered when this succeeds.
#[cfg(target_os = "windows")]
pub fn hardware_probe(hevc: bool) -> Option<ProbeResult> {
    static CACHE: OnceLock<Mutex<HashMap<bool, Option<ProbeResult>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(r) = cache.lock().ok().and_then(|c| c.get(&hevc).cloned()) {
        return r;
    }
    let mut found = None;
    for adapter in crate::d3d::adapters() {
        // SAFETY: live adapter.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let params = OpenParams {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: 4_000_000,
            profile: if hevc {
                CodecProfile::Hevc { level_idc: 153 }
            } else {
                CodecProfile::H264 {
                    profile: H264Profile::High,
                    level_idc: 0,
                }
            },
            adapter_luid: crate::d3d::luid_key(desc.AdapterLuid),
        };
        let open: Arc<backend::OpenFn> = Arc::new(|p: &OpenParams| {
            MftEncoder::open(Flavor::Hardware, p).map(|e| Box::new(e) as Box<dyn EncoderBackend>)
        });
        if let Ok(r) = probe(open, params, Duration::from_secs(8)) {
            found = Some(r);
            break;
        }
    }
    if let Ok(mut c) = cache.lock() {
        c.insert(hevc, found.clone());
    }
    found
}

/// Codecs this host can send: `H264` always (software fallback), `H265` when a hardware
/// encoder passed the test encode.
#[cfg(target_os = "windows")]
pub fn supported_codecs() -> Vec<String> {
    let mut list = vec!["H264".to_string()];
    if hardware_hevc_supported() {
        list.push("H265".to_string());
    }
    list
}

/// Whether hardware HEVC encoding works here.
#[cfg(target_os = "windows")]
pub fn hardware_hevc_supported() -> bool {
    hardware_probe(true).is_some()
}

/// RTP timestamp (90 kHz) of a host time.
pub fn rtp_timestamp_90khz(ns: i64) -> u32 {
    ((ns as i128 * 9 / 100_000) as i64) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        units: Vec<Vec<u8>>,
        hang: bool,
    }

    impl EncoderBackend for Fake {
        fn name(&self) -> String {
            "fake".into()
        }
        fn hardware(&self) -> bool {
            true
        }
        fn sequence_header(&self) -> Option<Vec<u8>> {
            None
        }
        fn encode(
            &mut self,
            _: &Frame,
            _: bool,
            out: &mut Vec<RawUnit>,
        ) -> Result<(), BackendError> {
            if self.hang {
                std::thread::sleep(Duration::from_secs(2));
            }
            out.extend(self.units.drain(..).map(|data| RawUnit {
                data,
                timestamp_ns: 0,
            }));
            Ok(())
        }
        fn set_bitrate(&mut self, _: u32) -> Result<(), BackendError> {
            Ok(())
        }
    }

    fn params() -> OpenParams {
        OpenParams {
            width: 64,
            height: 32,
            fps: 30,
            bitrate_bps: 1_000_000,
            profile: CodecProfile::h264_from_sdp("640c1f"),
            adapter_luid: 7,
        }
    }

    // SPS of High profile level 3.1, PPS, IDR slice; Annex B.
    const IDR_AU: &[u8] = &[
        0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0xac, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80, 0, 0, 0, 1,
        0x65, 0x88, 0x84,
    ];

    #[test]
    fn probe_reports_the_produced_profile() {
        let open: Arc<backend::OpenFn> = Arc::new(|_: &OpenParams| {
            Ok(Box::new(Fake {
                units: vec![IDR_AU.to_vec()],
                hang: false,
            }) as Box<dyn EncoderBackend>)
        });
        let r = probe(open, params(), Duration::from_secs(2)).unwrap();
        assert_eq!(
            r,
            ProbeResult {
                name: "fake".into(),
                adapter_luid: 7,
                sps_profile_level: vec![0x64, 0x00, 0x1f]
            }
        );
    }

    #[test]
    fn probe_fails_without_an_idr_or_in_time() {
        let empty: Arc<backend::OpenFn> = Arc::new(|_: &OpenParams| {
            Ok(Box::new(Fake {
                units: Vec::new(),
                hang: false,
            }) as Box<dyn EncoderBackend>)
        });
        assert!(probe(empty, params(), Duration::from_secs(2)).is_err());
        let stuck: Arc<backend::OpenFn> = Arc::new(|_: &OpenParams| {
            Ok(Box::new(Fake {
                units: Vec::new(),
                hang: true,
            }) as Box<dyn EncoderBackend>)
        });
        let started = std::time::Instant::now();
        assert!(probe(stuck, params(), Duration::from_millis(200))
            .unwrap_err()
            .contains("did not answer"));
        assert!(started.elapsed() < Duration::from_secs(1));
        let refused: Arc<backend::OpenFn> =
            Arc::new(|_: &OpenParams| Err(BackendError::Unavailable("no device".into())));
        assert!(probe(refused, params(), Duration::from_secs(2)).is_err());
    }

    #[test]
    fn rtp_clock_is_90_khz() {
        assert_eq!(rtp_timestamp_90khz(1_000_000_000), 90_000);
        assert_eq!(rtp_timestamp_90khz(33_333_333), 2_999);
        assert_eq!(
            rtp_timestamp_90khz(-1_000_000_000),
            90_000u32.wrapping_neg()
        );
    }

    #[test]
    fn test_frames_are_cpu_bgrx() {
        let f = test_frame(16, 8, 1);
        assert!(!f.key);
        match f.pixels {
            Pixels::Cpu(c) => assert_eq!(c.bytes.len(), 16 * 8 * 4),
            Pixels::Gpu { .. } => panic!("cpu frame expected"),
        }
    }
}
