//! Tests of NVENC's DMA-BUF route against the stand-ins: the CUDA driver and encode library of
//! `nvenc_fake.rs` (with CUDA's OpenGL interop), the EGL and GL of `egl_fake.rs` and the GBM of
//! `gbm_fake.rs`. They check the probe (device match, layouts, every way it can fail), the call
//! sequence of a session fed GPU pictures (import once per buffer, convert and scale into a
//! texture, copy it into the encoder's input on the GPU), going back to memory when an import
//! fails mid-stream, and that nothing (contexts, images, textures, registrations, descriptors)
//! is left behind whichever call fails.

use std::sync::{Arc, MutexGuard};

use super::backend::{BackendError, Codec, EncodedUnit, EncoderBackend};
use super::dmabuf::{
    self, DmaBufFrame, Route, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
};
use super::egl_fake::FakeEgl;
use super::gbm::GbmDevice;
use super::gbm_fake::FakeGbm;
use super::gpu;
use super::nvenc::{probe_route, NvEncoder, NvLibNames, NvRoute};
use super::nvenc_fake::{high, params, FakeNv};
use super::vaapi_fake::frame;
use crate::limits::ProfileLevel;
use crate::pixel::PixelBuffer;

/// An NVIDIA block-linear layout (as the driver lists them).
const NV_TILED: u64 = 0x0300_0000_0060_6015;
/// Another one, that EGL only takes as an external image.
const NV_EXTERNAL: u64 = 0x0300_0000_0060_6014;
/// One GBM cannot allocate.
const NV_NO_GBM: u64 = 0x0300_0000_0060_6013;

/// The three stand-ins, held for one test, and the process-wide DMA-BUF failures cleared
/// before and after.
struct Fakes {
    nv: FakeNv,
    gbm: FakeGbm,
    egl: FakeEgl,
    _guards: (
        MutexGuard<'static, ()>,
        MutexGuard<'static, ()>,
        MutexGuard<'static, ()>,
    ),
}

impl Fakes {
    fn get() -> Fakes {
        // Always in this order (NVENC, GBM, EGL); the VA-API tests take VA-API then GBM.
        let (g1, nv) = FakeNv::get();
        let (g2, gbm) = FakeGbm::get();
        let (g3, egl) = FakeEgl::get(gbm.node());
        dmabuf::clear_failures();
        let f = Fakes {
            nv,
            gbm,
            egl,
            _guards: (g1, g2, g3),
        };
        f.reset("", &format!("mods={NV_TILED:#x},{NV_NO_GBM:#x},0"), "");
        f
    }

    /// Resets the three stand-ins and connects CUDA's interop to the GL stand-in.
    fn reset(&self, nv: &str, gbm: &str, egl: &str) {
        self.nv.reset(nv);
        self.gbm.reset(gbm);
        self.egl.reset(egl);
        self.nv.set_gl(self.egl.hooks());
    }

    fn names(&self) -> NvLibNames {
        let mut names = self.nv.names();
        names.gl = self.egl.names();
        names
    }

    fn route(&self, only_gpu: bool) -> Arc<NvRoute> {
        Arc::new(probe_route(&self.names(), self.gbm.library(), only_gpu).unwrap())
    }

    /// Nothing of any session or probe is left in the stand-ins.
    fn all_freed(&self, what: &str) {
        assert_eq!(self.nv.errors(), "", "{what}: CUDA/NVENC");
        assert_eq!(self.egl.errors(), "", "{what}: EGL/GL");
        assert_eq!(
            self.nv.live(),
            0,
            "{what}: CUDA/NVENC leaked\n{}",
            self.nv.log()
        );
        assert_eq!(
            self.egl.live(),
            0,
            "{what}: EGL/GL leaked\n{}",
            self.egl.log()
        );
        assert_eq!(
            self.egl.stat("import_fds"),
            0,
            "{what}: imported buffers left open"
        );
    }
}

impl Drop for Fakes {
    fn drop(&mut self) {
        dmabuf::clear_failures();
    }
}

/// A DMA-BUF picture in a new buffer of the stand-in GBM, and its route.
fn gpu_frame(
    gbm: &Arc<GbmDevice>,
    (width, height): (u32, u32),
    fourcc: u32,
    modifier: u64,
    device: Option<u64>,
) -> (PixelBuffer, Arc<Route>) {
    let buffer = gbm.allocate(width, height, fourcc, &[modifier]).unwrap();
    assert_eq!(buffer.modifier, modifier);
    let planes = buffer.export().unwrap();
    let route = Route::new();
    let frame = DmaBufFrame {
        width,
        height,
        fourcc,
        modifier,
        planes,
        device,
        route: Arc::clone(&route),
        hold: Some(Box::new(buffer)),
    };
    (PixelBuffer::from_dmabuf(Arc::new(frame)), route)
}

/// What the stand-in's draw number `draw` wrote into a texture `width` bytes wide, row `y`.
fn pattern_row(draw: i32, width: usize, y: usize) -> Vec<u8> {
    (0..width)
        .map(|x| (draw as usize * 16 + x + 3 * y) as u8)
        .collect()
}

#[test]
fn the_probe_finds_the_nvidia_gpu_and_the_layouts_that_import() {
    let f = Fakes::get();
    let spec = format!("mods={NV_TILED:#x},{NV_EXTERNAL:#x}:1,{NV_NO_GBM:#x},0");
    f.reset("", &format!("mods={NV_TILED:#x},{NV_EXTERNAL:#x},0"), &spec);
    let route = probe_route(&f.names(), f.gbm.library(), true).unwrap();
    let caps = route_caps(&route);
    assert_eq!(caps.node, f.gbm.node());
    assert_eq!(Some(caps.device), dmabuf::device_of(f.gbm.node()));
    assert!(caps.only_gpu);
    // External-only layouts are not offered, GBM cannot make one, linear comes last.
    assert_eq!(
        caps.formats,
        [
            (DRM_FORMAT_XRGB8888, vec![NV_TILED, DRM_FORMAT_MOD_LINEAR]),
            (DRM_FORMAT_XBGR8888, vec![NV_TILED, DRM_FORMAT_MOD_LINEAR])
        ]
    );
    assert_eq!(f.egl.stat("imports"), 4, "every layout imported once");
    assert_eq!(f.egl.stat("draws"), 4, "and converted");
    assert_eq!(
        f.nv.log().matches("cuMemcpy2D_v2#").count(),
        4,
        "and copied into CUDA memory"
    );
    drop(route);
    f.all_freed("probe");
    assert_eq!(f.gbm.live(), 0);

    // An Intel GPU listed first (no CUDA device): the NVIDIA one is found after it.
    f.reset("", "mods=0", "devices=2;cuda=-1,0");
    let route = probe_route(&f.names(), f.gbm.library(), false).unwrap();
    assert!(!route_caps(&route).only_gpu);
    drop(route);
    f.all_freed("second device");

    // A layout that imports but does not convert is not offered.
    f.reset(
        "",
        &format!("mods={NV_TILED:#x},0"),
        &format!("reject={NV_TILED:#x}"),
    );
    let route = probe_route(&f.names(), f.gbm.library(), true).unwrap();
    assert_eq!(
        route_caps(&route).formats,
        [
            (DRM_FORMAT_XRGB8888, vec![DRM_FORMAT_MOD_LINEAR]),
            (DRM_FORMAT_XBGR8888, vec![DRM_FORMAT_MOD_LINEAR])
        ]
    );
    drop(route);
    f.all_freed("rejected layout");
}

/// The caps a route offers the capture.
fn route_caps(route: &NvRoute) -> dmabuf::ImportCaps {
    route.import_caps()
}

#[test]
fn the_probe_says_why_there_is_no_route() {
    let f = Fakes::get();
    let gbm_ok = format!("mods={NV_TILED:#x},0");
    for (nv, gbm, egl, why) in [
        // A hybrid laptop's Intel GPU, or Mesa alone: no EGL device is an NVIDIA GPU.
        ("", gbm_ok.as_str(), "cuda=-1", "no NVIDIA GPU"),
        ("", gbm_ok.as_str(), "no_device_ext=1", "cannot list GPUs"),
        (
            "",
            gbm_ok.as_str(),
            "no_dmabuf_ext=1",
            "EGL_EXT_image_dma_buf_import",
        ),
        (
            "",
            gbm_ok.as_str(),
            "no_image_ext=1",
            "glEGLImageTargetTexture2DOES",
        ),
        ("", gbm_ok.as_str(), "draw_fails=1", "no DMA-BUF layout"),
        (
            "",
            gbm_ok.as_str(),
            "mods=0x0300000000606014:1",
            "imports no",
        ),
        (
            "",
            &format!("{gbm_ok};fail_device=1"),
            "",
            "gbm_create_device",
        ),
        // EGL's CUDA device is not one CUDA lists.
        ("", gbm_ok.as_str(), "cuda=1", "CUDA has no device 1"),
        ("devices=0", gbm_ok.as_str(), "", "no NVIDIA GPU"),
    ] {
        f.reset(nv, gbm, egl);
        let e = match probe_route(&f.names(), f.gbm.library(), true) {
            Ok(_) => panic!("{nv} {gbm} {egl}: a route"),
            Err(e) => e,
        };
        assert!(e.contains(why), "{nv} {gbm} {egl}: {e}");
        f.all_freed(egl);
        assert_eq!(f.gbm.live(), 0, "{egl}");
    }
}

#[test]
fn gpu_pictures_are_converted_on_the_gpu_and_copied_into_the_input() {
    let f = Fakes::get();
    for (codec, full, fourcc, chroma444, size) in [
        (Codec::H264, false, DRM_FORMAT_XRGB8888, false, (1280, 720)),
        (Codec::H264, true, DRM_FORMAT_XBGR8888, false, (1280, 720)),
        // The size ladder: the picture is scaled to the session size in the same pass.
        (Codec::Hevc, false, DRM_FORMAT_XRGB8888, false, (640, 360)),
        // HEVC 4:4:4 10-bit sessions take GPU pictures too.
        (Codec::Hevc, true, DRM_FORMAT_XRGB8888, true, (1280, 720)),
    ] {
        let what = format!("{codec:?} full {full} {fourcc:08x} 444 {chroma444} {size:?}");
        f.reset("", &format!("mods={NV_TILED:#x},0"), "");
        let route = f.route(true);
        let draws_before = f.egl.stat("draws");
        let copies_before = f.nv.log().matches("cuMemcpy2D_v2#").count();
        let dev = f.gbm.device();
        let (full_size, picture_route) = gpu_frame(&dev, (1280, 720), fourcc, NV_TILED, None);
        let picture = full_size.sized(size.0 as usize, size.1 as usize);
        drop(full_size);
        let mut p = params(codec, ProfileLevel::HevcMainAuto, size.0, size.1);
        if codec == Codec::H264 {
            p.profile = high();
        }
        p.full_range = full;
        p.chroma444 = chroma444;
        let mut enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&route))).unwrap();
        assert_eq!(enc.chroma444(), chroma444, "{what}");
        assert!(enc.takes_gpu_picture(&picture), "{what}");
        let mut keys = Vec::new();
        for i in 0..4 {
            let mut unit = EncodedUnit::default();
            assert!(enc.encode(&picture, i == 2, &mut unit).unwrap(), "{what}");
            keys.push(unit.key_frame);
        }
        assert_eq!(keys, [true, false, true, false], "{what}");
        assert_eq!(
            f.egl.stat("imports") - 4,
            1,
            "{what}: the buffer imports once"
        );
        assert_eq!(f.egl.stat("draws") - draws_before, 4, "{what}");
        assert_eq!(
            f.nv.log().matches("cuMemcpy2D_v2#").count() - copies_before,
            4,
            "{what}: one copy on the GPU per picture, none from memory"
        );
        assert_eq!([f.egl.stat("src_w"), f.egl.stat("src_h")], [1280, 720]);
        assert_eq!(
            [f.egl.stat("dst_w"), f.egl.stat("dst_h")],
            [size.0 as i32, size.1 as i32],
            "{what}"
        );
        let (tex_w, tex_h) = if chroma444 {
            (size.0 * 2, size.1 * 3)
        } else {
            (size.0, size.1 * 3 / 2)
        };
        assert_eq!(
            [f.egl.stat("out_w"), f.egl.stat("out_h")],
            [tex_w as i32, tex_h as i32],
            "{what}"
        );
        assert_eq!(f.egl.stat("full"), i32::from(full), "{what}");
        assert_eq!(f.egl.stat("fourcc") as u32, fourcc, "{what}");
        assert_eq!(
            [f.egl.stat("mod_lo") as u32, f.egl.stat("mod_hi") as u32],
            [NV_TILED as u32, (NV_TILED >> 32) as u32],
            "{what}"
        );
        // The encoder's input holds what the last draw wrote, row by row.
        let pitch = f.nv.input_pitch();
        let input = f.nv.input(pitch * tex_h as usize);
        let draw = f.egl.stat("draws");
        for y in [0, 1, tex_h as usize / 2, tex_h as usize - 1] {
            assert_eq!(
                input[y * pitch..y * pitch + tex_w as usize],
                pattern_row(draw, tex_w as usize, y),
                "{what}: row {y}"
            );
        }
        assert!(!picture_route.refused(), "{what}");
        assert_eq!(f.egl.stat("import_fds"), 1, "{what}");
        drop(enc);
        drop((picture, dev, route));
        f.all_freed(&what);
        assert_eq!(f.gbm.live(), 0);
    }
}

#[test]
fn pictures_in_memory_take_the_cpu_path_as_before() {
    let f = Fakes::get();
    let route = f.route(true);
    let calls_after_probe = f.egl.log().lines().count();
    for with_route in [false, true] {
        let p = params(Codec::H264, high(), 640, 480);
        let mut enc =
            NvEncoder::open_with_route(&f.names(), &p, with_route.then(|| Arc::clone(&route)))
                .unwrap();
        let picture = frame(640, 480);
        assert!(!enc.takes_gpu_picture(&picture));
        let mut unit = EncodedUnit::default();
        assert!(enc.encode(&picture, false, &mut unit).unwrap());
        let pitch = f.nv.input_pitch();
        let input = f.nv.input(pitch * 480 * 3 / 2);
        let mut luma = vec![0u8; 640 * 480];
        let mut chroma = vec![0u8; 640 * 240];
        gpu::bgrx_to_nv12(
            &picture,
            640,
            480,
            640,
            480,
            &mut luma,
            640,
            &mut chroma,
            640,
            false,
        )
        .unwrap();
        for y in 0..480 {
            assert_eq!(
                input[y * pitch..y * pitch + 640],
                luma[y * 640..(y + 1) * 640]
            );
        }
        for y in 0..240 {
            let at = (480 + y) * pitch;
            assert_eq!(input[at..at + 640], chroma[y * 640..(y + 1) * 640]);
        }
        drop(enc);
    }
    // No EGL or GL call at all for pictures in memory.
    assert_eq!(f.egl.log().lines().count(), calls_after_probe);
    drop(route);
    f.all_freed("memory");
}

#[test]
fn gpu_pictures_the_session_cannot_take_are_left_alone() {
    let f = Fakes::get();
    f.reset("devices=2", "mods=0", "");
    let only = f.route(true);
    let shared = f.route(false);
    let dev = f.gbm.device();
    let size = (640, 480);
    let ours = dmabuf::device_of(f.gbm.node());
    let (same, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, ours);
    let (other, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, Some(0xfff0_0001));
    let (unknown, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, None);
    let p = params(Codec::H264, high(), 640, 480);
    let enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&only))).unwrap();
    assert!(enc.takes_gpu_picture(&same));
    assert!(!enc.takes_gpu_picture(&other), "another GPU's buffer");
    assert!(enc.takes_gpu_picture(&unknown), "the only GPU");
    assert!(
        !enc.takes_gpu_picture(&frame(640, 480)),
        "a picture in memory"
    );
    // A layout that failed before, or a route stopped for the process.
    dmabuf::forbid_layout(DRM_FORMAT_XRGB8888, 0);
    assert!(!enc.takes_gpu_picture(&same));
    dmabuf::clear_failures();
    dmabuf::forbid_all("test");
    assert!(!enc.takes_gpu_picture(&same));
    dmabuf::clear_failures();
    drop(enc);
    // Several render nodes: a buffer that does not say where it comes from stays in memory.
    let enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&shared))).unwrap();
    assert!(!enc.takes_gpu_picture(&unknown));
    assert!(enc.takes_gpu_picture(&same));
    drop(enc);
    // No route (the probe failed or never ran): nothing is taken.
    let enc = NvEncoder::open_with_route(&f.names(), &p, None).unwrap();
    assert!(!enc.takes_gpu_picture(&same));
    drop(enc);
    drop((only, shared));
    // The route's GPU is CUDA device 1, the session opens on device 0 (the first that
    // encodes): its pictures are not taken.
    f.reset("devices=2", "mods=0", "cuda=1");
    let second = f.route(true);
    let enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&second))).unwrap();
    assert_eq!(enc.name(), "NVENC (Fake RTX 0)");
    assert!(!enc.takes_gpu_picture(&same));
    drop(enc);
    drop(second);
    drop((same, other, unknown, dev));
    f.all_freed("not taken");
    assert_eq!(f.gbm.live(), 0);
}

#[test]
fn a_failed_import_goes_back_to_memory_and_keeps_the_session() {
    let f = Fakes::get();
    let dev = f.gbm.device();
    let p = params(Codec::H264, high(), 640, 480);
    let size = (640, 480);

    // The import of a linear buffer fails mid-stream: it is read back, the picture is a key
    // frame, the layout is not offered again and the GL side is released.
    let route = f.route(true);
    let (linear, picture_route) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, None);
    let (linear2, _) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, 0, None);
    let mut enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&route))).unwrap();
    let mut unit = EncodedUnit::default();
    assert!(enc.encode(&linear, false, &mut unit).unwrap() && unit.key_frame);
    assert!(enc.encode(&linear, false, &mut unit).unwrap() && !unit.key_frame);
    f.egl.config("reject=0");
    assert!(enc.encode(&linear2, false, &mut unit).unwrap());
    assert!(unit.key_frame, "the read-back picture starts over");
    assert!(picture_route.refused() || linear2.dmabuf().unwrap().route.refused());
    assert!(!dmabuf::layout_allowed(DRM_FORMAT_XRGB8888, 0));
    assert!(dmabuf::layout_allowed(DRM_FORMAT_XRGB8888, NV_TILED));
    assert!(
        !enc.takes_gpu_picture(&linear),
        "no more imports in this session"
    );
    assert_eq!(f.egl.stat("import_fds"), 0, "imports dropped");
    assert_eq!(f.egl.live(), 1, "only the route's display is left");
    // The read-back picture went through the CPU converter.
    let pitch = f.nv.input_pitch();
    let input = f.nv.input(pitch * 480 * 3 / 2);
    assert_eq!(
        input[0], 16,
        "black from the stand-in's zeroed buffer, video range"
    );
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap() && !unit.key_frame);
    drop(enc);
    dmabuf::clear_failures();

    // A tiled buffer whose conversion fails cannot be read back: it is skipped and the next
    // picture (from memory) is a key frame.
    f.egl.config("reject=");
    let (tiled, picture_route) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, NV_TILED, None);
    let mut enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&route))).unwrap();
    assert!(enc.encode(&tiled, false, &mut unit).unwrap());
    f.egl.config("draw_fails=1");
    assert!(enc.takes_gpu_picture(&tiled));
    assert!(!enc.encode(&tiled, false, &mut unit).unwrap(), "skipped");
    assert!(picture_route.refused());
    assert!(!dmabuf::layout_allowed(DRM_FORMAT_XRGB8888, NV_TILED));
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap() && unit.key_frame);
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap() && !unit.key_frame);
    drop(enc);
    f.egl.config("draw_fails=0");
    dmabuf::clear_failures();

    // CUDA cannot map the texture: not about the layout, so the route stops for the process.
    let (tiled2, picture_route) = gpu_frame(&dev, size, DRM_FORMAT_XRGB8888, NV_TILED, None);
    let mut enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&route))).unwrap();
    let maps = f.nv.log().matches("cuGraphicsMapResources#").count() as i32;
    f.nv.fail("cuGraphicsMapResources", maps + 1);
    assert!(!enc.encode(&tiled2, false, &mut unit).unwrap(), "skipped");
    assert!(picture_route.refused());
    assert!(
        !dmabuf::layout_allowed(DRM_FORMAT_XRGB8888, 0),
        "no layout any more"
    );
    assert!(enc.encode(&frame(640, 480), false, &mut unit).unwrap() && unit.key_frame);
    drop(enc);
    drop(route);
    drop((linear, linear2, tiled, tiled2, dev));
    f.all_freed("failed import");
    assert_eq!(f.gbm.live(), 0);
}

#[test]
fn a_capture_cycling_through_buffers_imports_each_once() {
    let f = Fakes::get();
    f.reset("", "mods=0", "");
    let route = f.route(true);
    let before = f.egl.stat("imports");
    let dev = f.gbm.device();
    let pictures: Vec<PixelBuffer> = (0..9)
        .map(|_| gpu_frame(&dev, (320, 240), DRM_FORMAT_XRGB8888, 0, None).0)
        .collect();
    let p = params(Codec::H264, high(), 320, 240);
    let mut enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(&route))).unwrap();
    let mut unit = EncodedUnit::default();
    for _ in 0..3 {
        for p in &pictures[..8] {
            assert!(enc.encode(p, false, &mut unit).unwrap());
        }
    }
    assert_eq!(f.egl.stat("imports") - before, 8);
    assert_eq!(f.egl.stat("textures"), 9, "one per buffer and the output");
    // A ninth buffer pushes out the least recently used one.
    assert!(enc.encode(&pictures[8], false, &mut unit).unwrap());
    assert!(enc.encode(&pictures[1], false, &mut unit).unwrap());
    assert_eq!(f.egl.stat("imports") - before, 9);
    assert_eq!(f.egl.stat("import_fds"), 8);
    assert!(enc.encode(&pictures[0], false, &mut unit).unwrap());
    assert_eq!(f.egl.stat("imports") - before, 10);
    assert_eq!(f.egl.stat("import_fds"), 8);
    assert_eq!(
        f.egl.stat("textures"),
        9,
        "evicted buffers' textures are deleted"
    );
    drop(enc);
    drop((pictures, dev, route));
    f.all_freed("cache");
}

/// Every call of a session fed GPU pictures fails in turn, in either stand-in: no failure of
/// the route is an error of the session, nothing is left open and no call order rule breaks.
#[test]
fn every_failing_call_of_the_gpu_route_is_survived_without_leaks() {
    let f = Fakes::get();
    let gbm_spec = format!("mods={NV_TILED:#x},0");
    let dev = GbmDevice::open_with(f.gbm.library(), f.gbm.node()).unwrap();
    let pictures = [
        gpu_frame(&dev, (640, 480), DRM_FORMAT_XRGB8888, NV_TILED, None).0,
        gpu_frame(&dev, (640, 480), DRM_FORMAT_XRGB8888, 0, None).0,
    ];
    let session = |f: &Fakes, route: &Arc<NvRoute>| -> Result<(), BackendError> {
        let p = params(Codec::Hevc, ProfileLevel::HevcMainAuto, 320, 240);
        let mut enc = NvEncoder::open_with_route(&f.names(), &p, Some(Arc::clone(route)))?;
        let mut unit = EncodedUnit::default();
        for i in 0..4 {
            let picture = pictures[i % 2].sized(320, 240);
            enc.encode(&picture, i == 2, &mut unit)?;
        }
        Ok(())
    };
    let calls = |log: String| -> Vec<(String, i32)> {
        log.lines()
            .filter_map(|l| {
                let (name, n) = l.split_once('#')?;
                Some((name.to_string(), n.parse().ok()?))
            })
            .collect()
    };
    // Calls of the session alone (the probe's are tried below).
    f.reset("", &gbm_spec, "");
    let route = f.route(true);
    let (nv_before, egl_before) = (calls(f.nv.log()), calls(f.egl.log()));
    session(&f, &route).unwrap();
    drop(route);
    let nv_calls: Vec<_> = calls(f.nv.log()).split_off(nv_before.len());
    let egl_calls: Vec<_> = calls(f.egl.log()).split_off(egl_before.len());
    assert!(egl_calls.len() > 30, "{} GL calls", egl_calls.len());
    let mut failed_sessions = 0;
    for (which, list) in [("nv", &nv_calls), ("egl", &egl_calls)] {
        for (name, n) in list {
            dmabuf::clear_failures();
            f.reset("", &gbm_spec, "");
            let route = f.route(true);
            // The probe made calls too: fail the n-th call of the session.
            let offset = |log: String| calls(log).iter().filter(|(c, _)| c == name).count() as i32;
            match which {
                "nv" => f.nv.fail(name, offset(f.nv.log()) + n),
                _ => f.egl.fail(name, offset(f.egl.log()) + n),
            }
            let r = session(&f, &route);
            failed_sessions += usize::from(r.is_err());
            drop(route);
            f.all_freed(&format!("failing {which} {name}#{n}: {r:?}"));
            // Only the encoder's own calls may fail the session; the route falls back.
            if which == "egl" || name.starts_with("cuGraphics") {
                assert!(r.is_ok(), "failing {name}#{n}: {r:?}");
            }
        }
    }
    assert!(failed_sessions > 5, "{failed_sessions}");
    drop((pictures, dev));
    assert_eq!(f.gbm.live(), 0);
}

/// Every call of the probe fails in turn: it gives a route or a reason, and leaves nothing.
#[test]
fn every_failing_call_of_the_probe_is_survived_without_leaks() {
    let f = Fakes::get();
    let gbm_spec = format!("mods={NV_TILED:#x},0");
    f.reset("", &gbm_spec, "");
    let route = f.route(true);
    drop(route);
    let calls = |log: String| -> Vec<(String, i32)> {
        log.lines()
            .filter_map(|l| {
                let (name, n) = l.split_once('#')?;
                Some((name.to_string(), n.parse().ok()?))
            })
            .collect()
    };
    let (nv_calls, egl_calls) = (calls(f.nv.log()), calls(f.egl.log()));
    assert!(egl_calls.len() > 30, "{} EGL/GL calls", egl_calls.len());
    let mut refused = 0;
    for (which, list) in [("nv", &nv_calls), ("egl", &egl_calls)] {
        for (name, n) in list {
            f.reset("", &gbm_spec, "");
            match which {
                "nv" => f.nv.fail(name, *n),
                _ => f.egl.fail(name, *n),
            }
            let r = probe_route(&f.names(), f.gbm.library(), true);
            refused += usize::from(r.is_err());
            drop(r);
            f.all_freed(&format!("failing {which} {name}#{n}"));
            assert_eq!(f.gbm.live(), 0, "failing {name}#{n}");
        }
    }
    assert!(refused > 20, "{refused}");
}
