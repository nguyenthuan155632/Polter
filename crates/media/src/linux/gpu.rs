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

/// Rows per band when a conversion is split across threads (even, so NV12 bands hold whole
/// chroma rows).
const BAND_ROWS: usize = 64;
/// Pictures below this many pixels are converted on the calling thread only.
const THREADED_PIXELS: usize = 1280 * 720;

/// Runs `fill(first_row, parts)` once per band of [`BAND_ROWS`] picture rows, where `parts`
/// holds that band's piece of every plane (`(plane, bytes per band)`). Large pictures are
/// converted on up to four threads.
fn in_bands<F>(rows: usize, pixels: usize, planes: Vec<(&mut [u8], usize)>, fill: F)
where
    F: Fn(usize, &mut [&mut [u8]]) + Sync,
{
    let count = rows.div_ceil(BAND_ROWS);
    let mut bands: Vec<Vec<&mut [u8]>> = (0..count).map(|_| Vec::new()).collect();
    for (plane, per_band) in planes {
        for (band, part) in bands.iter_mut().zip(plane.chunks_mut(per_band.max(1))) {
            band.push(part);
        }
    }
    let run = |(i, mut parts): (usize, Vec<&mut [u8]>)| fill(i * BAND_ROWS, &mut parts);
    if pixels < THREADED_PIXELS {
        bands.into_iter().enumerate().for_each(run);
        return;
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 4);
    let per_worker = count.div_ceil(workers).max(1);
    let mut all = bands.into_iter().enumerate();
    std::thread::scope(|scope| {
        for _ in 1..workers {
            let chunk: Vec<_> = all.by_ref().take(per_worker).collect();
            let run = &run;
            scope.spawn(move || chunk.into_iter().for_each(run));
        }
        all.for_each(run);
    });
}

/// Where the pixels of a `width` x `height` picture come from in a frame of another size
/// (nearest pixel), with the padding up to `pad_width` x `pad_height` repeating the edge.
struct Sampler<'a> {
    src: &'a [u8],
    stride: usize,
    /// Source column of every output column.
    cols: Vec<usize>,
    src_h: usize,
    height: usize,
}

impl<'a> Sampler<'a> {
    fn new(frame: &'a PixelBuffer, width: usize, height: usize, pad_width: usize) -> Sampler<'a> {
        let (src_w, src_h) = (frame.width(), frame.height());
        Sampler {
            src: frame.bytes(),
            stride: frame.stride(),
            cols: (0..pad_width)
                .map(|x| (x.min(width - 1) * src_w / width).min(src_w - 1))
                .collect(),
            src_h,
            height,
        }
    }

    /// Source row of output row `y`.
    fn row(&self, y: usize) -> usize {
        (y.min(self.height - 1) * self.src_h / self.height).min(self.src_h - 1)
    }

    /// B, G, R of output column `x` in source row `row`.
    fn pixel(&self, row: usize, x: usize) -> [u8; 3] {
        let at = row * self.stride + self.cols[x] * 4;
        [self.src[at], self.src[at + 1], self.src[at + 2]]
    }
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
    if frame.width() == 0 || frame.height() == 0 || width < 2 || height < 2 {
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
    let sampler = Sampler::new(frame, width, height, pad_width);
    let luma = &mut luma[..luma_pitch * (pad_height - 1) + pad_width];
    let chroma = &mut chroma[..chroma_pitch * (pad_height / 2 - 1) + pad_width];
    let planes = vec![
        (luma, luma_pitch * BAND_ROWS),
        (chroma, chroma_pitch * BAND_ROWS / 2),
    ];
    in_bands(
        pad_height,
        pad_width * pad_height,
        planes,
        |first, parts| {
            let [luma, chroma] = parts else { return };
            let rows = (pad_height - first).min(BAND_ROWS);
            for pair in 0..rows / 2 {
                let y = first + pair * 2;
                let (r0, r1) = (sampler.row(y), sampler.row(y + 1));
                let (l0, rest) = luma[pair * 2 * luma_pitch..].split_at_mut(luma_pitch);
                let l1 = &mut rest[..pad_width];
                let uv = &mut chroma[pair * chroma_pitch..pair * chroma_pitch + pad_width];
                for x in (0..pad_width).step_by(2) {
                    let p = [
                        sampler.pixel(r0, x),
                        sampler.pixel(r0, x + 1),
                        sampler.pixel(r1, x),
                        sampler.pixel(r1, x + 1),
                    ];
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
        },
    );
    Ok(())
}

/// 10-bit BT.709 Y, Cb and Cr of a B, G, R pixel, limited (64-940, 64-960) or full range
/// (0-1023), rounded as H.273 defines the quantization.
pub(crate) fn yuv444_10(p: [u8; 3], full_range: bool) -> [u16; 3] {
    const KR: f32 = 0.2126;
    const KB: f32 = 0.0722;
    let (b, g, r) = (
        f32::from(p[0]) / 255.0,
        f32::from(p[1]) / 255.0,
        f32::from(p[2]) / 255.0,
    );
    let y = KR * r + (1.0 - KR - KB) * g + KB * b;
    let cb = (b - y) / (2.0 * (1.0 - KB));
    let cr = (r - y) / (2.0 * (1.0 - KR));
    let (ys, cs, y0) = if full_range {
        (1023.0, 1023.0, 0.0)
    } else {
        (876.0, 896.0, 64.0)
    };
    let q = |v: f32| v.round().clamp(0.0, 1023.0) as u16;
    [q(ys * y + y0), q(cs * cb + 512.0), q(cs * cr + 512.0)]
}

/// Converts a BGRX frame to planar 10-bit 4:4:4 (the NVENC `YUV444_10BIT` layout): three
/// planes of `plane_rows` rows of `pitch` bytes, Y then Cb then Cr, each sample a little-endian
/// 16-bit word with the value in its 10 high bits. Scaling and edge padding as
/// [`bgrx_to_nv12`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn bgrx_to_yuv444_10(
    frame: &PixelBuffer,
    width: usize,
    height: usize,
    pad_width: usize,
    pad_height: usize,
    out: &mut [u8],
    pitch: usize,
    plane_rows: usize,
    full_range: bool,
) -> Result<(), String> {
    if frame.width() == 0 || frame.height() == 0 || width == 0 || height == 0 {
        return Err("empty frame".into());
    }
    let pad_width = pad_width.max(width);
    let pad_height = pad_height.max(height);
    if pitch < pad_width * 2 || plane_rows < pad_height || out.len() < pitch * plane_rows * 3 {
        return Err("4:4:4 planes are smaller than the picture".into());
    }
    let sampler = Sampler::new(frame, width, height, pad_width);
    let (y_plane, rest) = out.split_at_mut(pitch * plane_rows);
    let (u_plane, v_plane) = rest.split_at_mut(pitch * plane_rows);
    let used = pitch * pad_height;
    let planes = vec![
        (&mut y_plane[..used], pitch * BAND_ROWS),
        (&mut u_plane[..used], pitch * BAND_ROWS),
        (&mut v_plane[..used], pitch * BAND_ROWS),
    ];
    in_bands(
        pad_height,
        pad_width * pad_height,
        planes,
        |first, parts| {
            let [y_part, u_part, v_part] = parts else {
                return;
            };
            let rows = (pad_height - first).min(BAND_ROWS);
            for i in 0..rows {
                let row = sampler.row(first + i);
                let at = i * pitch;
                for x in 0..pad_width {
                    let s = yuv444_10(sampler.pixel(row, x), full_range);
                    for (plane, value) in [&mut *y_part, &mut *u_part, &mut *v_part]
                        .into_iter()
                        .zip(s)
                    {
                        plane[at + x * 2..at + x * 2 + 2]
                            .copy_from_slice(&(value << 6).to_le_bytes());
                    }
                }
            }
        },
    );
    Ok(())
}

/// Converts a BGRX frame to packed 10-bit 4:4:4 (`Y410`, the VA-API `YUV444_10` surface
/// format): one little-endian 32-bit word per pixel with Cb in bits 0-9, Y in 10-19, Cr in
/// 20-29 and alpha (opaque) in 30-31. Scaling and edge padding as [`bgrx_to_nv12`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn bgrx_to_y410(
    frame: &PixelBuffer,
    width: usize,
    height: usize,
    pad_width: usize,
    pad_height: usize,
    out: &mut [u8],
    pitch: usize,
    full_range: bool,
) -> Result<(), String> {
    if frame.width() == 0 || frame.height() == 0 || width == 0 || height == 0 {
        return Err("empty frame".into());
    }
    let pad_width = pad_width.max(width);
    let pad_height = pad_height.max(height);
    if pitch < pad_width * 4 || out.len() < pitch * (pad_height - 1) + pad_width * 4 {
        return Err("Y410 plane is smaller than the picture".into());
    }
    let sampler = Sampler::new(frame, width, height, pad_width);
    let out = &mut out[..pitch * (pad_height - 1) + pad_width * 4];
    let planes = vec![(out, pitch * BAND_ROWS)];
    in_bands(
        pad_height,
        pad_width * pad_height,
        planes,
        |first, parts| {
            let [part] = parts else { return };
            let rows = (pad_height - first).min(BAND_ROWS);
            for i in 0..rows {
                let row = sampler.row(first + i);
                let line = &mut part[i * pitch..i * pitch + pad_width * 4];
                for (x, px) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let [y, u, v] = yuv444_10(sampler.pixel(row, x), full_range);
                    let word = u32::from(u) | u32::from(y) << 10 | u32::from(v) << 20 | 3 << 30;
                    px.copy_from_slice(&word.to_le_bytes());
                }
            }
        },
    );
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
    fn yuv444_10_colours_are_bt709() {
        // White, black, red, green, blue, worked out from H.273 (BT.709 weights, 10 bits).
        for (bgr, limited, full) in [
            ([255u8, 255, 255], [940u16, 512, 512], [1023u16, 512, 512]),
            ([0, 0, 0], [64, 512, 512], [0, 512, 512]),
            ([0, 0, 255], [250, 409, 960], [217, 395, 1023]),
            ([0, 255, 0], [691, 167, 105], [732, 118, 47]),
            ([255, 0, 0], [127, 960, 471], [74, 1023, 465]),
        ] {
            assert_eq!(yuv444_10(bgr, false), limited, "{bgr:?}");
            assert_eq!(yuv444_10(bgr, true), full, "{bgr:?}");
        }
        // Grey keeps neutral chroma in both ranges.
        assert_eq!(yuv444_10([128, 128, 128], false), [504, 512, 512]);
        assert_eq!(yuv444_10([128, 128, 128], true), [514, 512, 512]);
    }

    #[test]
    fn planar_444_layout_padding_and_scaling() {
        // 3x2 picture: red, green, blue on the first row; white on the second.
        let mut bytes = vec![0u8; 16 * 2];
        bytes[..12].copy_from_slice(&[0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0]);
        bytes[16..28].fill(255);
        let frame = PixelBuffer::from_bgrx(3, 2, 16, Arc::new(bytes));
        // Padded to 4x3 in planes of 4 rows, 10-byte pitch.
        let (pitch, rows) = (10, 4);
        let mut out = vec![0xaau8; pitch * rows * 3];
        bgrx_to_yuv444_10(&frame, 3, 2, 4, 3, &mut out, pitch, rows, false).unwrap();
        let at = |plane: usize, y: usize, x: usize| {
            let o = plane * pitch * rows + y * pitch + x * 2;
            u16::from_le_bytes([out[o], out[o + 1]])
        };
        let red = yuv444_10([0, 0, 255], false);
        let blue = yuv444_10([255, 0, 0], false);
        for (plane, value) in red.iter().enumerate() {
            assert_eq!(at(plane, 0, 0), value << 6);
        }
        assert_eq!(at(0, 0, 2) >> 6, blue[0]);
        // The padding column repeats blue, the padding row repeats white.
        assert_eq!(at(2, 0, 3) >> 6, blue[2]);
        assert_eq!(at(0, 2, 1) >> 6, 940);
        assert_eq!(at(1, 2, 3) >> 6, 512);
        // The low six bits are zero, and nothing past the padded picture is written.
        assert_eq!(at(0, 1, 0) & 0x3f, 0);
        assert_eq!(out[8], 0xaa);
        assert_eq!(out[pitch * 3], 0xaa);
        // Scaled from 3x2 to 6x4, full range.
        let mut big = vec![0u8; 12 * 4 * 3];
        bgrx_to_yuv444_10(&frame, 6, 4, 6, 4, &mut big, 12, 4, true).unwrap();
        assert_eq!(u16::from_le_bytes([big[2], big[3]]) >> 6, 217);
        assert_eq!(
            u16::from_le_bytes([big[12 * 3], big[12 * 3 + 1]]) >> 6,
            1023
        );
        assert!(bgrx_to_yuv444_10(&frame, 3, 2, 4, 3, &mut out, 6, rows, false).is_err());
        assert!(bgrx_to_yuv444_10(&frame, 3, 2, 4, 3, &mut out[..50], pitch, rows, false).is_err());
    }

    #[test]
    fn y410_packs_cb_y_cr_and_alpha() {
        let bytes = [0u8, 0, 255, 0, 255, 255, 255, 0];
        let frame = PixelBuffer::from_bgrx(2, 1, 8, Arc::new(bytes.to_vec()));
        let mut out = vec![0u8; 16 * 2];
        bgrx_to_y410(&frame, 2, 1, 3, 2, &mut out, 16, true).unwrap();
        let word = |i: usize| u32::from_le_bytes(out[i * 4..i * 4 + 4].try_into().unwrap());
        let [y, u, v] = yuv444_10([0, 0, 255], true);
        let red = u32::from(u) | u32::from(y) << 10 | u32::from(v) << 20 | 3 << 30;
        assert_eq!(word(0), red);
        assert_eq!(word(1), 1023 << 10 | 512 | 512 << 20 | 3 << 30);
        // Padding repeats the last column and row.
        assert_eq!(word(2), word(1));
        assert_eq!(word(4), red);
        assert_eq!(word(3), 0, "past the padded width");
        assert!(bgrx_to_y410(&frame, 2, 1, 3, 2, &mut out, 8, true).is_err());
    }

    #[test]
    fn large_pictures_convert_the_same_on_several_threads() {
        // Above the threaded size, with an odd number of bands and odd padding.
        let (w, h) = (1922usize, 1090usize);
        let stride = w * 4;
        let bytes: Vec<u8> = (0..stride * h).map(|i| (i * 7 % 251) as u8).collect();
        let frame = PixelBuffer::from_bgrx(w, h, stride, Arc::new(bytes));
        let (pw, ph) = (1936, 1104);
        let mut luma = vec![0u8; pw * ph];
        let mut chroma = vec![0u8; pw * ph / 2];
        bgrx_to_nv12(&frame, w, h, pw, ph, &mut luma, pw, &mut chroma, pw, false).unwrap();
        for (x, y) in [(0, 0), (1921, 1089), (5, 700), (1935, 1103), (1000, 64)] {
            let (r, c) = (y.min(h - 1), x.min(w - 1));
            let at = r * stride + c * 4;
            let src = frame.bytes();
            assert_eq!(
                luma[y * pw + x],
                super::super::backend::luma(src[at], src[at + 1], src[at + 2]),
                "{x},{y}"
            );
        }
        let mut planes = vec![0u8; pw * 2 * ph * 3];
        bgrx_to_yuv444_10(&frame, w, h, pw, ph, &mut planes, pw * 2, ph, false).unwrap();
        let mut packed = vec![0u8; pw * 4 * ph];
        bgrx_to_y410(&frame, w, h, pw, ph, &mut packed, pw * 4, false).unwrap();
        for (x, y) in [(0, 0), (1921, 1089), (5, 700), (1935, 1103), (1000, 64)] {
            let (r, c) = (y.min(h - 1), x.min(w - 1));
            let at = r * stride + c * 4;
            let src = frame.bytes();
            let want = yuv444_10([src[at], src[at + 1], src[at + 2]], false);
            let o = y * pw * 2 + x * 2;
            let cr = 2 * pw * 2 * ph + o;
            assert_eq!(u16::from_le_bytes([planes[o], planes[o + 1]]) >> 6, want[0]);
            assert_eq!(
                u16::from_le_bytes([planes[cr], planes[cr + 1]]) >> 6,
                want[2]
            );
            let p = y * pw * 4 + x * 4;
            let word = u32::from_le_bytes(packed[p..p + 4].try_into().unwrap());
            assert_eq!((word >> 10) & 1023, u32::from(want[0]), "{x},{y}");
        }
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
