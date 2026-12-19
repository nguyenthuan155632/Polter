//! GPU video encoding: the list of GPU backends (NVENC, then VA-API) and the pieces they share:
//! library loading, a cached probe that cannot hang the caller, rate-control and level choices,
//! the BGRX to NV12 conversion and the parameter-set check on key frames.

use std::ffi::{c_void, CString};
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::Duration;

use super::backend::{BackendKind, Capabilities, Codec};
use crate::limits::{H264Level, H264Profile, ProfileLevel};
use crate::pixel::PixelBuffer;

/// GPU backends in the order they are tried.
pub(crate) fn backends() -> Vec<BackendKind> {
    vec![super::nvenc::KIND, super::vaapi::KIND]
}

/// How long a probe may take before the backend counts as unusable. A driver that hangs in its
/// probe leaves one parked thread behind; the host goes on without that backend.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs `probe` once per process on its own thread and caches the result. Callers wait at most
/// `timeout` (the first time only).
pub(crate) fn cached_probe(
    cell: &'static OnceLock<Result<Capabilities, String>>,
    name: &'static str,
    timeout: Duration,
    probe: fn() -> Result<Capabilities, String>,
) -> Result<Capabilities, String> {
    cell.get_or_init(|| probe_with_timeout(name, timeout, probe))
        .clone()
}

/// Runs `probe` on a new thread and waits for it at most `timeout`.
pub(crate) fn probe_with_timeout<F>(
    name: &str,
    timeout: Duration,
    probe: F,
) -> Result<Capabilities, String>
where
    F: FnOnce() -> Result<Capabilities, String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(format!("{name} probe"))
        .spawn(move || {
            let _ = tx.send(probe());
        });
    if let Err(e) = spawned {
        return Err(format!("{name}: cannot start the probe thread: {e}"));
    }
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "{name}: the driver did not answer within {} s",
            timeout.as_secs()
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(format!("{name}: the probe failed")),
    }
}

/// A C bit field inside a 32-bit word: its first bit and its width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bits {
    shift: u32,
    width: u32,
}

impl Bits {
    /// A field of `width` bits starting at bit `shift`.
    pub(crate) const fn new(shift: u32, width: u32) -> Bits {
        Bits { shift, width }
    }

    fn mask(self) -> u32 {
        if self.width >= 32 {
            u32::MAX
        } else {
            (1u32 << self.width) - 1
        }
    }

    /// Writes `value` (cut to the field width) into `word`.
    pub(crate) fn set(self, word: &mut u32, value: u32) {
        let mask = self.mask();
        *word = (*word & !(mask << self.shift)) | ((value & mask) << self.shift);
    }

    /// Reads the field from `word`.
    pub(crate) fn get(self, word: u32) -> u32 {
        (word >> self.shift) & self.mask()
    }
}

/// A shared library opened at run time. Closing happens on drop, after everything that used
/// its symbols is gone (owners keep the `Library` as their last field).
pub(crate) struct Library {
    handle: *mut c_void,
    name: String,
}

// SAFETY: a dlopen handle may be used and closed from any thread.
unsafe impl Send for Library {}
// SAFETY: the handle is never changed after opening, and dlsym may be called from any thread.
unsafe impl Sync for Library {}

impl Library {
    /// Opens `name` (a soname or a path) with local symbol binding.
    pub(crate) fn open(name: &str) -> Result<Library, String> {
        let c_name = CString::new(name).map_err(|_| format!("bad library name {name:?}"))?;
        // SAFETY: c_name is a valid NUL-terminated string; dlopen has no other preconditions.
        let handle = unsafe { libc::dlopen(c_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!("{name} is not installed or cannot be loaded"));
        }
        Ok(Library {
            handle,
            name: name.to_string(),
        })
    }

    /// Looks up `symbol` as a function pointer of type `T`.
    ///
    /// # Safety
    /// `T` must be the `unsafe extern "C" fn` type that matches the C declaration of `symbol`.
    pub(crate) unsafe fn function<T: Copy>(&self, symbol: &str) -> Result<T, String> {
        assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
        let c_symbol = CString::new(symbol).map_err(|_| format!("bad symbol {symbol:?}"))?;
        // SAFETY: the handle is open; the name is NUL-terminated.
        let ptr = unsafe { libc::dlsym(self.handle, c_symbol.as_ptr()) };
        if ptr.is_null() {
            return Err(format!("{} has no {symbol}", self.name));
        }
        // SAFETY: T is a pointer-sized function pointer type matching the symbol (caller's
        // contract); a non-null data pointer from dlsym is a valid code address on this ABI.
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the handle came from dlopen and is closed once.
        unsafe {
            libc::dlclose(self.handle);
        }
    }
}

/// Rate-control buffer of the constant-bitrate mode, in bits: a tenth of a second, and never
/// less than two frames, so an IDR can be larger than a P frame without long queues.
pub(crate) fn vbv_bits(bitrate_bps: u32, fps: u32) -> u32 {
    let tenth = bitrate_bps / 10;
    let two_frames = (u64::from(bitrate_bps) * 2 / u64::from(fps.max(1))) as u32;
    tenth.max(two_frames).max(16_384)
}

/// H.264 profile used for a negotiated profile/level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AvcProfile {
    /// Constrained Baseline (CAVLC, no 8x8 transform).
    ConstrainedBaseline,
    /// Main (CABAC).
    Main,
    /// High (CABAC, 8x8 transform).
    High,
}

impl AvcProfile {
    /// `profile_idc` of the SPS.
    pub(crate) fn idc(self) -> u8 {
        match self {
            AvcProfile::ConstrainedBaseline => 66,
            AvcProfile::Main => 77,
            AvcProfile::High => 100,
        }
    }
}

/// Splits a negotiated H.264 profile/level into the profile and the `level_idc` asked for
/// (`None` when the level is left to the encoder).
pub(crate) fn avc_profile(profile: ProfileLevel) -> (AvcProfile, Option<u8>) {
    match profile {
        ProfileLevel::H264(p, level) => {
            let profile = match p {
                H264Profile::Baseline => AvcProfile::ConstrainedBaseline,
                H264Profile::Main => AvcProfile::Main,
                H264Profile::High => AvcProfile::High,
            };
            let level = match level {
                H264Level::L3_0 => Some(30),
                H264Level::L3_1 => Some(31),
                H264Level::L3_2 => Some(32),
                H264Level::L4_0 => Some(40),
                H264Level::L4_1 => Some(41),
                H264Level::L4_2 => Some(42),
                H264Level::L5_0 => Some(50),
                H264Level::L5_1 => Some(51),
                H264Level::L5_2 => Some(52),
                H264Level::Auto => None,
            };
            (profile, level)
        }
        ProfileLevel::HevcMainAuto => (AvcProfile::High, None),
    }
}

/// Table A-1 of H.264: level_idc, MaxMBPS, MaxFS.
const AVC_LEVELS: [(u8, u64, u64); 19] = [
    (10, 1_485, 99),
    (11, 3_000, 396),
    (12, 6_000, 396),
    (13, 11_880, 396),
    (20, 11_880, 396),
    (21, 19_800, 792),
    (22, 20_250, 1_620),
    (30, 40_500, 1_620),
    (31, 108_000, 3_600),
    (32, 216_000, 5_120),
    (40, 245_760, 8_192),
    (41, 245_760, 8_192),
    (42, 522_240, 8_704),
    (50, 589_824, 22_080),
    (51, 983_040, 36_864),
    (52, 2_073_600, 36_864),
    (60, 4_177_920, 139_264),
    (61, 8_355_840, 139_264),
    (62, 16_711_680, 139_264),
];

/// Smallest H.264 level for the picture size and frame rate, raised to the negotiated level
/// when one was given: the stream then says what the viewer agreed to, unless it needs more.
pub(crate) fn avc_level_idc(width: u32, height: u32, fps: u32, negotiated: Option<u8>) -> u8 {
    let w_mbs = u64::from(width.div_ceil(16));
    let h_mbs = u64::from(height.div_ceil(16));
    let frame = w_mbs * h_mbs;
    let rate = frame * u64::from(fps.max(1));
    let needed = AVC_LEVELS
        .iter()
        .find(|(_, max_rate, max_frame)| {
            let edge = ((max_frame * 8) as f64).sqrt() as u64;
            frame <= *max_frame && rate <= *max_rate && w_mbs <= edge && h_mbs <= edge
        })
        .map(|(idc, _, _)| *idc)
        .unwrap_or(62);
    needed.max(negotiated.unwrap_or(0))
}

/// HEVC Main tier: general_level_idc, MaxLumaPs, MaxLumaSr.
const HEVC_LEVELS: [(u8, u64, u64); 13] = [
    (30, 36_864, 552_960),
    (60, 122_880, 3_686_400),
    (63, 245_760, 7_372_800),
    (90, 552_960, 16_588_800),
    (93, 983_040, 33_177_600),
    (120, 2_228_224, 66_846_720),
    (123, 2_228_224, 133_693_440),
    (150, 8_912_896, 267_386_880),
    (153, 8_912_896, 534_773_760),
    (156, 8_912_896, 1_069_547_520),
    (180, 35_651_584, 1_069_547_520),
    (183, 35_651_584, 2_139_095_040),
    (186, 35_651_584, 4_278_190_080),
];

/// Smallest HEVC Main tier level for the picture size and frame rate.
pub(crate) fn hevc_level_idc(width: u32, height: u32, fps: u32) -> u8 {
    let luma = u64::from(width) * u64::from(height);
    let rate = luma * u64::from(fps.max(1));
    HEVC_LEVELS
        .iter()
        .find(|(_, max_ps, max_sr)| {
            let edge = ((max_ps * 8) as f64).sqrt() as u64;
            luma <= *max_ps
                && rate <= *max_sr
                && u64::from(width) <= edge
                && u64::from(height) <= edge
        })
        .map(|(idc, _, _)| *idc)
        .unwrap_or(186)
}

/// Converts a BGRX frame to NV12, BT.709 limited range or full range (the colour the encoders
/// signal).
///
/// The picture is `width` x `height` (even); a frame of another size is scaled to it (nearest
/// pixel). Rows and columns past the picture up to `pad_width` x `pad_height` repeat the edge so
/// the encoder does not spend bits on garbage in the cropped area.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bgrx_to_nv12(
    frame: &PixelBuffer,
    width: usize,
    height: usize,
    pad_width: usize,
    pad_height: usize,
    luma: &mut [u8],
    luma_pitch: usize,
    chroma: &mut [u8],
    chroma_pitch: usize,
    full_range: bool,
) -> Result<(), String> {
    let (src_w, src_h, stride) = (frame.width(), frame.height(), frame.stride());
    let src = frame.bytes();
    if src_w == 0 || src_h == 0 || width < 2 || height < 2 {
        return Err("empty frame".into());
    }
    let pad_width = pad_width.max(width) & !1;
    let pad_height = pad_height.max(height) & !1;
    if luma_pitch < pad_width
        || chroma_pitch < pad_width
        || luma.len() < luma_pitch * (pad_height - 1) + pad_width
        || chroma.len() < chroma_pitch * (pad_height / 2 - 1) + pad_width
    {
        return Err("NV12 planes are smaller than the picture".into());
    }
    // Source column of every output column (scaled, then edge-repeated into the padding).
    let cols: Vec<usize> = (0..pad_width)
        .map(|x| (x.min(width - 1) * src_w / width).min(src_w - 1))
        .collect();
    let row_of = |y: usize| (y.min(height - 1) * src_h / height).min(src_h - 1);
    let pixel = |row: usize, col: usize| -> [u8; 3] {
        let at = row * stride + col * 4;
        [src[at], src[at + 1], src[at + 2]]
    };
    for y in (0..pad_height).step_by(2) {
        let (r0, r1) = (row_of(y), row_of(y + 1));
        let (l0, rest) = luma[y * luma_pitch..].split_at_mut(luma_pitch);
        let l1 = &mut rest[..pad_width];
        let uv = &mut chroma[(y / 2) * chroma_pitch..(y / 2) * chroma_pitch + pad_width];
        for x in (0..pad_width).step_by(2) {
            let (c0, c1) = (cols[x], cols[x + 1]);
            let p = [pixel(r0, c0), pixel(r0, c1), pixel(r1, c0), pixel(r1, c1)];
            l0[x] = luma_of(p[0], full_range);
            l0[x + 1] = luma_of(p[1], full_range);
            l1[x] = luma_of(p[2], full_range);
            l1[x + 1] = luma_of(p[3], full_range);
            let sum = |i: usize| p.iter().map(|q| i32::from(q[i])).sum::<i32>();
            let (u, v) = chroma_of(sum(0), sum(1), sum(2), full_range);
            uv[x] = u;
            uv[x + 1] = v;
        }
    }
    Ok(())
}

/// BT.709 luma of a B, G, R pixel; the same fixed-point weights as the software encoder's
/// converter, so every backend produces the same picture.
fn luma_of(p: [u8; 3], full_range: bool) -> u8 {
    if full_range {
        super::backend::luma_full(p[0], p[1], p[2])
    } else {
        super::backend::luma(p[0], p[1], p[2])
    }
}

/// BT.709 Cb and Cr from the channel sums of a 2x2 block (same weights as the software
/// encoder's converter).
fn chroma_of(b4: i32, g4: i32, r4: i32, full_range: bool) -> (u8, u8) {
    if full_range {
        return super::backend::chroma_full(b4, g4, r4);
    }
    let u = ((-6_596 * r4 - 22_189 * g4 + 28_785 * b4 + (1 << 17)) >> 18) + 128;
    let v = ((28_785 * r4 - 26_145 * g4 - 2_640 * b4 + (1 << 17)) >> 18) + 128;
    (u.clamp(0, 255) as u8, v.clamp(0, 255) as u8)
}

/// Copies a BGRX frame into a `width` x `height` BGRX plane of `pitch` bytes per row, scaling
/// (nearest pixel) when the frame has another size.
pub(crate) fn copy_bgrx(
    frame: &PixelBuffer,
    width: usize,
    height: usize,
    dst: &mut [u8],
    pitch: usize,
) -> Result<(), String> {
    let (src_w, src_h, stride) = (frame.width(), frame.height(), frame.stride());
    let src = frame.bytes();
    if src_w == 0 || src_h == 0 || width == 0 || height == 0 {
        return Err("empty frame".into());
    }
    if pitch < width * 4 || dst.len() < pitch * (height - 1) + width * 4 {
        return Err("BGRX plane is smaller than the picture".into());
    }
    for y in 0..height {
        let row = &mut dst[y * pitch..y * pitch + width * 4];
        if src_w == width && src_h == height {
            row.copy_from_slice(&src[y * stride..y * stride + width * 4]);
        } else {
            let sy = (y * src_h / height).min(src_h - 1);
            for x in 0..width {
                let sx = (x * src_w / width).min(src_w - 1);
                let at = sy * stride + sx * 4;
                row[x * 4..x * 4 + 4].copy_from_slice(&src[at..at + 4]);
            }
        }
    }
    Ok(())
}

/// NAL units of an Annex B stream: `(nal_unit_type, start of the start code, end)`.
pub(crate) fn nal_units(codec: Codec, data: &[u8]) -> Vec<(u8, usize, usize)> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let begin = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((begin, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &(begin, payload)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|s| s.0).unwrap_or(data.len());
        if payload >= end {
            continue;
        }
        let kind = match codec {
            Codec::H264 => data[payload] & 0x1f,
            Codec::Hevc => (data[payload] >> 1) & 0x3f,
        };
        out.push((kind, begin, end));
    }
    out
}

/// Keeps the last parameter sets a backend emitted and makes sure every key frame carries them.
#[derive(Default)]
pub(crate) struct ParameterSets {
    saved: Vec<u8>,
}

impl ParameterSets {
    /// Checks the key frame in `unit`: parameter sets present are remembered; when some are
    /// missing, the ones of the last complete key frame are put in front. Fails when there is
    /// nothing to add.
    pub(crate) fn complete_key_frame(
        &mut self,
        codec: Codec,
        unit: &mut Vec<u8>,
    ) -> Result<(), String> {
        let nals = nal_units(codec, unit);
        let wanted: &[u8] = match codec {
            Codec::H264 => &[7, 8],
            Codec::Hevc => &[32, 33, 34],
        };
        if wanted.iter().all(|t| nals.iter().any(|n| n.0 == *t)) {
            self.saved.clear();
            for &(kind, begin, end) in &nals {
                if wanted.contains(&kind) {
                    let payload = &unit[begin..end];
                    let skip = if payload.starts_with(&[0, 0, 0, 1]) {
                        4
                    } else {
                        3
                    };
                    self.saved.extend_from_slice(&[0, 0, 0, 1]);
                    self.saved.extend_from_slice(&payload[skip..]);
                }
            }
            return Ok(());
        }
        if self.saved.is_empty() {
            return Err("the key frame has no parameter sets".into());
        }
        unit.splice(0..0, self.saved.iter().copied());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn bits_set_and_get() {
        let b = Bits::new(6, 4);
        let mut w = 0xffff_ffff;
        b.set(&mut w, 0);
        assert_eq!(w, !(0xf << 6));
        b.set(&mut w, 0x1_5);
        assert_eq!(b.get(w), 5);
    }

    #[test]
    fn levels_follow_the_tables() {
        assert_eq!(avc_level_idc(1280, 720, 30, None), 31);
        assert_eq!(avc_level_idc(1920, 1080, 30, None), 40);
        assert_eq!(avc_level_idc(1920, 1080, 60, None), 42);
        assert_eq!(avc_level_idc(2560, 1440, 60, None), 51);
        assert_eq!(avc_level_idc(3840, 2160, 60, None), 52);
        assert_eq!(avc_level_idc(1280, 720, 30, Some(51)), 51);
        assert_eq!(hevc_level_idc(1920, 1080, 60), 123);
        assert_eq!(hevc_level_idc(3840, 2160, 30), 150);
        assert_eq!(hevc_level_idc(3840, 2160, 60), 153);
        assert_eq!(hevc_level_idc(1280, 720, 30), 93);
    }

    #[test]
    fn vbv_is_short_but_holds_two_frames() {
        assert_eq!(vbv_bits(10_000_000, 60), 1_000_000);
        assert_eq!(vbv_bits(10_000_000, 5), 4_000_000);
        assert_eq!(vbv_bits(1000, 60), 16_384);
    }

    #[test]
    fn nv12_colours_are_bt709_limited() {
        // White, black, red, green, blue 2x2 blocks.
        for (bgrx, y, u, v) in [
            ([255u8, 255, 255, 0], 235u8, 128u8, 128u8),
            ([0, 0, 0, 0], 16, 128, 128),
            ([0, 0, 255, 0], 63, 102, 240),
            ([0, 255, 0, 0], 173, 42, 26),
            ([255, 0, 0, 0], 32, 240, 118),
        ] {
            let bytes: Vec<u8> = bgrx.iter().cycle().take(16).copied().collect();
            let frame = PixelBuffer::from_bgrx(2, 2, 8, Arc::new(bytes));
            let mut luma = [0u8; 4];
            let mut chroma = [0u8; 2];
            bgrx_to_nv12(&frame, 2, 2, 2, 2, &mut luma, 2, &mut chroma, 2, false).unwrap();
            assert_eq!(luma, [y; 4]);
            assert_eq!(chroma, [u, v], "{bgrx:?}");
        }
    }

    #[test]
    fn nv12_colours_are_bt709_full_range() {
        // White, black, red, green, blue 2x2 blocks.
        for (bgrx, y, u, v) in [
            ([255u8, 255, 255, 0], 255u8, 128u8, 128u8),
            ([0, 0, 0, 0], 0, 128, 128),
            ([0, 0, 255, 0], 54, 99, 255),
            ([0, 255, 0, 0], 182, 30, 12),
            ([255, 0, 0, 0], 18, 255, 116),
        ] {
            let bytes: Vec<u8> = bgrx.iter().cycle().take(16).copied().collect();
            let frame = PixelBuffer::from_bgrx(2, 2, 8, Arc::new(bytes));
            let mut luma = [0u8; 4];
            let mut chroma = [0u8; 2];
            bgrx_to_nv12(&frame, 2, 2, 2, 2, &mut luma, 2, &mut chroma, 2, true).unwrap();
            assert_eq!(luma, [y; 4], "{bgrx:?}");
            assert_eq!(chroma, [u, v], "{bgrx:?}");
        }
    }

    #[test]
    fn nv12_pads_with_the_edge_and_scales() {
        let mut bytes = vec![0u8; 4 * 4 * 2];
        bytes[4 * 4..].fill(255); // second row white
        let frame = PixelBuffer::from_bgrx(4, 2, 16, Arc::new(bytes));
        let mut luma = vec![0u8; 8 * 6];
        let mut chroma = vec![0u8; 8 * 3];
        bgrx_to_nv12(&frame, 4, 2, 8, 6, &mut luma, 8, &mut chroma, 8, false).unwrap();
        assert!(luma[..8].iter().all(|v| *v == 16));
        assert!(luma[8..].iter().all(|v| *v == 235));
        // Scaled down to 2x2 from 4x2.
        let mut small = vec![0u8; 4];
        bgrx_to_nv12(&frame, 2, 2, 2, 2, &mut small, 2, &mut chroma, 2, false).unwrap();
        assert_eq!(small, [16, 16, 235, 235]);
        assert!(bgrx_to_nv12(
            &frame,
            4,
            2,
            8,
            6,
            &mut luma[..10],
            8,
            &mut chroma,
            8,
            false
        )
        .is_err());
    }

    #[test]
    fn key_frames_get_their_parameter_sets() {
        let mut sets = ParameterSets::default();
        let first = vec![
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9,
        ];
        let mut unit = first.clone();
        sets.complete_key_frame(Codec::H264, &mut unit).unwrap();
        assert_eq!(unit, first);
        let mut bare = vec![0, 0, 0, 1, 0x65, 7];
        sets.complete_key_frame(Codec::H264, &mut bare).unwrap();
        assert_eq!(
            bare,
            [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 7]
        );
        let mut none = ParameterSets::default();
        assert!(none
            .complete_key_frame(Codec::Hevc, &mut vec![0, 0, 1, 0x26, 1])
            .is_err());
        let types: Vec<u8> = nal_units(Codec::Hevc, &[0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1])
            .iter()
            .map(|n| n.0)
            .collect();
        assert_eq!(types, [32, 33]);
    }

    #[test]
    fn probe_timeout_does_not_block() {
        let start = std::time::Instant::now();
        let r = probe_with_timeout("slow", Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_secs(30));
            Err("never".into())
        });
        assert!(r.unwrap_err().contains("did not answer"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
