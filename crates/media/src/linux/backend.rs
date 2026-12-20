//! The interface every Linux video encoder backend implements (NVENC, VA-API, openh264), and
//! the list `VideoEncoder` picks one from per session. Windows implements it too, with the Media
//! Foundation encoders of `polter-win-media` (hardware first, then the software H.264 one).
//!
//! Contract for implementations:
//! - `encode` is synchronous: it returns the access unit of the frame it was given, or nothing
//!   when rate control skipped the frame. No B-frames, no reordering, no lookahead.
//! - Output is Annex B (start codes). Every IDR carries its SPS and PPS (and VPS for HEVC)
//!   in the same access unit, so a viewer can join at any key frame.
//! - `force_idr` makes this frame an IDR. A bitrate or frame-rate change must not cause one
//!   unless the backend cannot avoid it.
//! - Any error from `encode` means the backend is unusable: `VideoEncoder` drops it and opens
//!   the next one in the list, then forces an IDR. Do not retry internally for long; a call that
//!   hangs stalls only the encoder thread, never capture.
//! - Backends are opened, used and dropped on the encoder thread only; drop closes them.

use crate::limits::ProfileLevel;
use crate::pixel::PixelBuffer;

/// Video codec of a backend instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
}

/// Everything a backend needs to open a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpenParams {
    /// Coded width in pixels (may be odd; backends pad or crop as they need).
    pub width: u32,
    /// Coded height in pixels (may be odd).
    pub height: u32,
    /// Codec to produce.
    pub codec: Codec,
    /// Expected frame rate, frames per second (at least 1).
    pub fps: u32,
    /// Target bitrate, bits per second.
    pub bitrate_bps: u32,
    /// Negotiated profile and level (`HevcMainAuto` for HEVC).
    pub profile: ProfileLevel,
    /// Encode full range (0-255) instead of video range, when the backend can; see
    /// [`EncoderBackend::full_range`].
    pub full_range: bool,
    /// Encode HEVC Main 4:4:4 10 (10-bit, chroma at full resolution) instead of 4:2:0, when
    /// the backend can; see [`EncoderBackend::chroma444`]. Never asked of H.264.
    pub chroma444: bool,
    /// Highest frame QP to start with (`None`: uncapped); see [`EncoderBackend::set_max_qp`].
    pub max_qp: Option<u32>,
}

/// What a backend can do on this machine, as found by its probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Capabilities {
    /// H.264 encoding works.
    pub h264: bool,
    /// HEVC encoding works.
    pub hevc: bool,
    /// Largest width the backend encodes.
    pub max_width: u32,
    /// Largest height the backend encodes.
    pub max_height: u32,
}

impl Capabilities {
    /// Whether `codec` at `width` x `height` is within these capabilities.
    pub fn allows(&self, codec: Codec, width: u32, height: u32) -> bool {
        let codec_ok = match codec {
            Codec::H264 => self.h264,
            Codec::Hevc => self.hevc,
        };
        codec_ok && width <= self.max_width && height <= self.max_height
    }
}

/// Why a backend could not open or keep encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackendError {
    /// The library, driver or device is not there; the text says what to install or check.
    Unavailable(String),
    /// The backend works but not with these parameters (codec, size, profile).
    Unsupported(String),
    /// A call failed while opening or encoding.
    Failed(String),
}

impl core::fmt::Display for BackendError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            BackendError::Unavailable(s) | BackendError::Unsupported(s) => f.write_str(s),
            BackendError::Failed(s) => write!(f, "encoder failed: {s}"),
        }
    }
}

/// One encoded access unit, written by [`EncoderBackend::encode`].
#[derive(Debug, Default)]
pub(crate) struct EncodedUnit {
    /// Annex B bytes; the caller clears it before each call and reuses the allocation.
    pub data: Vec<u8>,
    /// Whether the unit is an IDR (with parameter sets).
    pub key_frame: bool,
}

/// An open encoder session.
pub(crate) trait EncoderBackend: Send {
    /// Short name for stats and logs, for example "openh264" or "VA-API (iHD)".
    fn name(&self) -> &str;

    /// Codec this session produces.
    fn codec(&self) -> Codec;

    /// Encodes one BGRX frame of the opened size. Returns `Ok(true)` with `out` filled, or
    /// `Ok(false)` when the frame was skipped by rate control.
    fn encode(
        &mut self,
        frame: &PixelBuffer,
        force_idr: bool,
        out: &mut EncodedUnit,
    ) -> Result<bool, BackendError>;

    /// Changes the target bitrate in place.
    fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError>;

    /// Changes the expected frame rate in place.
    fn set_fps(&mut self, fps: u32) -> Result<(), BackendError>;

    /// Caps the QP of the next frames (`None` lifts the cap). Backends without a cap ignore it.
    fn set_max_qp(&mut self, _qp: Option<u32>) -> Result<(), BackendError> {
        Ok(())
    }

    /// Whether the session encodes full range (and says so in its VUI); `false` when it was
    /// not asked to or cannot.
    fn full_range(&self) -> bool {
        false
    }

    /// Whether the session encodes HEVC Main 4:4:4 10 (and its SPS says so); `false` when it
    /// was not asked to or cannot, and then it encodes 8-bit 4:2:0.
    fn chroma444(&self) -> bool {
        false
    }

    /// Whether `encode` takes this picture as it is when it is in GPU memory (a DMA-BUF on
    /// Linux). Backends that say no get it read back into memory, or not at all (then the
    /// capture is told to go back to memory). A backend that says yes and then fails to import
    /// the picture refuses the picture's route itself, skips or reads it back, and makes the
    /// next picture it encodes a key frame.
    fn takes_gpu_picture(&self, _frame: &PixelBuffer) -> bool {
        false
    }
}

/// A kind of backend: how to probe it and how to open it.
#[derive(Clone, Copy)]
pub(crate) struct BackendKind {
    /// Name used in logs before a session exists.
    pub name: &'static str,
    /// Finds out whether the backend works here. Must be cheap after the first call (cache the
    /// result) and must not hang: it runs when the host lists its codecs.
    pub probe: fn() -> Result<Capabilities, String>,
    /// Opens a session.
    pub open: fn(&OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError>,
}

/// GPU backends in preference order (NVENC, then VA-API).
#[cfg(target_os = "linux")]
pub(crate) fn gpu_backends() -> Vec<BackendKind> {
    super::gpu::backends()
}

/// All backends in preference order. A session tries first those found able to encode its
/// codec in its colour format (a second GPU may encode HEVC 4:4:4 where the first cannot),
/// then the rest, each in this order.
#[cfg(target_os = "linux")]
pub(crate) fn all_backends() -> Vec<BackendKind> {
    let mut list = gpu_backends();
    list.push(super::openh264::KIND);
    list
}

/// All backends in the order `VideoEncoder` tries them: the hardware Media Foundation
/// encoder, then the software H.264 one.
#[cfg(target_os = "windows")]
pub(crate) fn all_backends() -> Vec<BackendKind> {
    crate::windows::encode::backends()
}

/// The backend of last resort: kept after a failure (a fresh instance may work) instead of
/// being excluded for the rest of the session.
#[cfg(target_os = "linux")]
pub(crate) const LAST_RESORT: &str = super::openh264::KIND.name;
/// The backend of last resort: kept after a failure (a fresh instance may work) instead of
/// being excluded for the rest of the session.
#[cfg(target_os = "windows")]
pub(crate) const LAST_RESORT: &str = crate::windows::encode::SOFTWARE;

/// What to install when no backend works.
#[cfg(target_os = "linux")]
pub(crate) const NO_ENCODER: &str = super::openh264::MISSING;
/// What to install when no backend works.
#[cfg(target_os = "windows")]
pub(crate) const NO_ENCODER: &str = crate::windows::encode::MISSING;

/// A 4:2:0 picture in three planes with even dimensions (I420), the input format of software
/// encoders. Buffers are reused across frames of the same size.
#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
pub(crate) struct I420 {
    /// Even width (the source width rounded up).
    pub width: usize,
    /// Even height (the source height rounded up).
    pub height: usize,
    /// Luma, `width` bytes per row.
    pub y: Vec<u8>,
    /// Cb, `width / 2` bytes per row.
    pub u: Vec<u8>,
    /// Cr, `width / 2` bytes per row.
    pub v: Vec<u8>,
}

/// Luma, Cb and Cr slices of one band of rows.
#[cfg(target_os = "linux")]
type Band<'a> = ((&'a mut [u8], &'a mut [u8]), &'a mut [u8]);

/// Rows per band when the conversion is split across threads.
#[cfg(target_os = "linux")]
const BAND_ROWS: usize = 128;
/// Pictures below this many pixels are converted on the calling thread only.
#[cfg(target_os = "linux")]
const THREADED_PIXELS: usize = 1280 * 720;

#[cfg(target_os = "linux")]
impl I420 {
    /// Converts a BGRX picture: BT.709 matrix, limited (video) range or full range, chroma
    /// sited at the centre of each 2x2 block, which is what the SPS colour description
    /// announces. Odd sizes are padded by repeating the last column or row.
    pub fn convert_from(&mut self, frame: &PixelBuffer, full_range: bool) {
        let (w, h) = (frame.width(), frame.height());
        let (cw, ch) = (w + (w & 1), h + (h & 1));
        if (self.width, self.height) != (cw, ch) {
            self.width = cw;
            self.height = ch;
            self.y = vec![0; cw * ch];
            self.u = vec![128; cw * ch / 4];
            self.v = vec![128; cw * ch / 4];
        }
        if w == 0 || h == 0 {
            return;
        }
        let stride = frame.stride();
        let src = frame.bytes();
        let row = |y: usize| -> &[u8] {
            let y = y.min(h - 1);
            &src[y * stride..y * stride + w * 4]
        };
        let half = cw / 2;
        let bands = self
            .y
            .chunks_mut(cw * BAND_ROWS)
            .zip(self.u.chunks_mut(half * BAND_ROWS / 2))
            .zip(self.v.chunks_mut(half * BAND_ROWS / 2))
            .enumerate();
        let convert_band = |(band, ((y_band, u_band), v_band)): (usize, Band<'_>)| {
            let first_row = band * BAND_ROWS;
            for (pair, ((y_rows, u_row), v_row)) in y_band
                .chunks_mut(cw * 2)
                .zip(u_band.chunks_mut(half))
                .zip(v_band.chunks_mut(half))
                .enumerate()
            {
                let top = first_row + pair * 2;
                let (y0, y1) = y_rows.split_at_mut(cw);
                if full_range {
                    convert_row_pair::<true>(row(top), row(top + 1), y0, y1, u_row, v_row);
                } else {
                    convert_row_pair::<false>(row(top), row(top + 1), y0, y1, u_row, v_row);
                }
            }
        };
        if cw * ch < THREADED_PIXELS {
            bands.for_each(convert_band);
            return;
        }
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .clamp(1, 4);
        let all: Vec<_> = bands.collect();
        let per_worker = all.len().div_ceil(workers);
        let mut all = all.into_iter();
        std::thread::scope(|scope| {
            for _ in 1..workers {
                let chunk: Vec<_> = all.by_ref().take(per_worker).collect();
                scope.spawn(move || chunk.into_iter().for_each(convert_band));
            }
            all.for_each(convert_band);
        });
    }
}

/// Limited-range BT.709 luma of one pixel (B, G, R order), 16-bit fixed point:
/// 219/255 x (0.2126, 0.7152, 0.0722) x 65536.
#[cfg(target_os = "linux")]
#[inline(always)]
pub(crate) fn luma(b: u8, g: u8, r: u8) -> u8 {
    ((11_966 * u32::from(r) + 40_255 * u32::from(g) + 4_064 * u32::from(b) + 32_768) >> 16) as u8
        + 16
}

/// Limited-range BT.709 Cb and Cr from the sums of a 2x2 block's channels, 16-bit fixed point:
/// 224/255 x the BT.709 colour-difference weights x 65536, divided by 4 for the sums.
#[cfg(target_os = "linux")]
#[inline(always)]
fn chroma(b4: i32, g4: i32, r4: i32) -> (u8, u8) {
    let u = ((-6_596 * r4 - 22_189 * g4 + 28_785 * b4 + (1 << 17)) >> 18) + 128;
    let v = ((28_785 * r4 - 26_145 * g4 - 2_640 * b4 + (1 << 17)) >> 18) + 128;
    (u as u8, v as u8)
}

/// Full-range BT.709 luma of one pixel (B, G, R order), 16-bit fixed point:
/// (0.2126, 0.7152, 0.0722) x 65536.
#[cfg(target_os = "linux")]
#[inline(always)]
pub(crate) fn luma_full(b: u8, g: u8, r: u8) -> u8 {
    ((13_933 * u32::from(r) + 46_871 * u32::from(g) + 4_732 * u32::from(b) + 32_768) >> 16) as u8
}

/// Full-range BT.709 Cb and Cr from the sums of a 2x2 block's channels, 16-bit fixed point:
/// the BT.709 colour-difference weights x 65536, divided by 4 for the sums. Pure blue and red
/// reach 128 + 128, so the result is clamped.
#[cfg(target_os = "linux")]
#[inline(always)]
pub(crate) fn chroma_full(b4: i32, g4: i32, r4: i32) -> (u8, u8) {
    let u = ((-7_509 * r4 - 25_259 * g4 + 32_768 * b4 + (1 << 17)) >> 18) + 128;
    let v = ((32_768 * r4 - 29_764 * g4 - 3_004 * b4 + (1 << 17)) >> 18) + 128;
    (u.clamp(0, 255) as u8, v.clamp(0, 255) as u8)
}

/// Luma of one pixel in the chosen range.
#[cfg(target_os = "linux")]
#[inline(always)]
fn luma_in<const FULL: bool>(b: u8, g: u8, r: u8) -> u8 {
    if FULL {
        luma_full(b, g, r)
    } else {
        luma(b, g, r)
    }
}

/// Cb and Cr of a 2x2 block's channel sums in the chosen range.
#[cfg(target_os = "linux")]
#[inline(always)]
fn chroma_in<const FULL: bool>(b4: i32, g4: i32, r4: i32) -> (u8, u8) {
    if FULL {
        chroma_full(b4, g4, r4)
    } else {
        chroma(b4, g4, r4)
    }
}

/// Converts two source rows of BGRX into two luma rows and one row of each chroma plane.
/// Written as a plain loop over 2-pixel chunks so the compiler vectorizes it.
#[cfg(target_os = "linux")]
fn convert_row_pair<const FULL: bool>(
    top: &[u8],
    bottom: &[u8],
    y0: &mut [u8],
    y1: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
) {
    let pairs = top.len() / 8;
    for (((((t, b), y0), y1), u), v) in top
        .as_chunks::<8>()
        .0
        .iter()
        .zip(bottom.as_chunks::<8>().0)
        .zip(y0.as_chunks_mut::<2>().0)
        .zip(y1.as_chunks_mut::<2>().0)
        .zip(u.iter_mut())
        .zip(v.iter_mut())
    {
        y0[0] = luma_in::<FULL>(t[0], t[1], t[2]);
        y0[1] = luma_in::<FULL>(t[4], t[5], t[6]);
        y1[0] = luma_in::<FULL>(b[0], b[1], b[2]);
        y1[1] = luma_in::<FULL>(b[4], b[5], b[6]);
        let sum = |i: usize| {
            i32::from(t[i]) + i32::from(t[i + 4]) + i32::from(b[i]) + i32::from(b[i + 4])
        };
        (*u, *v) = chroma_in::<FULL>(sum(0), sum(1), sum(2));
    }
    // An odd width leaves one pixel per row; it is repeated into the padding column.
    if top.len() % 8 == 4 {
        let (t, b) = (&top[pairs * 8..], &bottom[pairs * 8..]);
        let at = pairs * 2;
        let (yt, yb) = (
            luma_in::<FULL>(t[0], t[1], t[2]),
            luma_in::<FULL>(b[0], b[1], b[2]),
        );
        y0[at..at + 2].fill(yt);
        y1[at..at + 2].fill(yb);
        let sum = |i: usize| 2 * (i32::from(t[i]) + i32::from(b[i]));
        (u[pairs], v[pairs]) = chroma_in::<FULL>(sum(0), sum(1), sum(2));
    }
}
