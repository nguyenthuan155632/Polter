//! Cursor fingerprint and CSS shape tests. AppKit only vends the system cursors on the main
//! thread once the application object exists, so this file runs its own `main` (no libtest
//! harness) and calls every test on the main thread.

#![allow(deprecated)]

#[cfg(target_os = "macos")]
mod mac {
    use std::collections::HashSet;

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, Message};
    use objc2_app_kit::{
        NSBitmapImageRep, NSCalibratedRGBColorSpace, NSColorSpace, NSColorSpaceName, NSCursor,
        NSDeviceCMYKColorSpace, NSImage,
    };
    use objc2_foundation::{NSPoint, NSSize};
    use polter_media::cursor::{cursor_digest, cursor_look, sample_cursor};

    #[allow(clippy::too_many_arguments)]
    fn make_rep(
        width: isize,
        height: isize,
        samples_per_pixel: isize,
        has_alpha: bool,
        planar: bool,
        color_space: &NSColorSpaceName,
        row_stride: isize,
        bits_per_pixel: isize,
    ) -> Retained<NSBitmapImageRep> {
        // SAFETY: A null planes pointer asks AppKit to allocate the pixel storage.
        unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width,
            height,
            8,
            samples_per_pixel,
            has_alpha,
            planar,
            color_space,
            row_stride,
            bits_per_pixel,
        )
    }
    .expect("bitmap rep")
    }

    // The rep's pixel storage is mutable AppKit memory reached through a shared reference.
    #[allow(clippy::mut_from_ref)]
    fn bitmap_bytes(rep: &NSBitmapImageRep, count: usize) -> &mut [u8] {
        let ptr = rep.bitmapData();
        assert!(!ptr.is_null());
        // SAFETY: The rep owns at least `count` bytes of pixel storage.
        unsafe { std::slice::from_raw_parts_mut(ptr, count) }
    }

    fn cursor_with(rep: &NSBitmapImageRep, size: NSSize, anchor_px: NSPoint) -> Retained<NSCursor> {
        let image = NSImage::initWithSize(NSImage::alloc(), size);
        image.addRepresentation(rep);
        NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &image, anchor_px)
    }

    fn calibrated_rgb() -> &'static NSColorSpaceName {
        // SAFETY: Reading an immutable AppKit constant.
        unsafe { NSCalibratedRGBColorSpace }
    }

    fn all_known_system_cursors_have_distinct_deterministic_fingerprints_and_expected_css_names() {
        let cases: Vec<(&str, Retained<NSCursor>, &str)> = vec![
            ("arrow", NSCursor::arrowCursor(), "default"),
            ("iBeam", NSCursor::IBeamCursor(), "text"),
            (
                "iBeamCursorForVerticalLayout",
                NSCursor::IBeamCursorForVerticalLayout(),
                "text",
            ),
            ("pointingHand", NSCursor::pointingHandCursor(), "pointer"),
            ("openHand", NSCursor::openHandCursor(), "grab"),
            ("closedHand", NSCursor::closedHandCursor(), "grabbing"),
            (
                "resizeLeftRight",
                NSCursor::resizeLeftRightCursor(),
                "ew-resize",
            ),
            ("resizeLeft", NSCursor::resizeLeftCursor(), "ew-resize"),
            ("resizeRight", NSCursor::resizeRightCursor(), "ew-resize"),
            ("resizeUpDown", NSCursor::resizeUpDownCursor(), "ns-resize"),
            ("resizeUp", NSCursor::resizeUpCursor(), "ns-resize"),
            ("resizeDown", NSCursor::resizeDownCursor(), "ns-resize"),
            ("crosshair", NSCursor::crosshairCursor(), "crosshair"),
            (
                "operationNotAllowed",
                NSCursor::operationNotAllowedCursor(),
                "not-allowed",
            ),
        ];

        let mut seen = HashSet::new();
        for (label, cursor, expected_css) in &cases {
            let first = cursor_digest(cursor);
            let second = cursor_digest(cursor);
            assert!(first.is_some(), "Expected a fingerprint for {label}");
            assert_eq!(
                first, second,
                "Expected deterministic fingerprint for {label}"
            );
            if let Some(fp) = first {
                assert!(seen.insert(fp), "Expected distinct fingerprint for {label}");
            }
            assert_eq!(
                cursor_look(cursor),
                *expected_css,
                "Unexpected CSS shape for {label}"
            );
        }
        assert_eq!(seen.len(), cases.len());
    }

    fn current_cursor_shape_returns_valid_shape() {
        let shape = sample_cursor();
        assert!(!shape.is_empty());
        if let Some(current) = NSCursor::currentSystemCursor() {
            assert_eq!(shape, cursor_look(&current));
        }
    }

    fn same_raw_bytes_with_different_color_space_do_not_collide() {
        let (width, height) = (16isize, 16isize);
        let rgb_rep = make_rep(
            width,
            height,
            4,
            true,
            false,
            calibrated_rgb(),
            width * 4,
            32,
        );
        // SAFETY: Reading an immutable AppKit constant.
        let cmyk_name = unsafe { NSDeviceCMYKColorSpace };
        let cmyk_rep = make_rep(width, height, 4, false, false, cmyk_name, width * 4, 32);
        let byte_count = (width * height * 4) as usize;
        let rgb = bitmap_bytes(&rgb_rep, byte_count);
        let cmyk = bitmap_bytes(&cmyk_rep, byte_count);
        for i in 0..byte_count {
            let value = (i.wrapping_mul(37) ^ 0x5A) as u8;
            rgb[i] = value;
            cmyk[i] = value;
        }
        let size = NSSize::new(width as f64, height as f64);
        let hot = NSPoint::new(4.0, 4.0);
        let rgb_cursor = cursor_with(&rgb_rep, size, hot);
        let cmyk_cursor = cursor_with(&cmyk_rep, size, hot);
        let rgb_fp = cursor_digest(&rgb_cursor).expect("rgb fingerprint");
        let cmyk_fp = cursor_digest(&cmyk_cursor).expect("cmyk fingerprint");
        assert_ne!(rgb_fp, cmyk_fp);
    }

    fn planar_bitmap_differing_only_in_plane1_does_not_collide() {
        let (width, height) = (16isize, 16isize);
        let make_planar_cursor = |plane1_fill: u8| -> Retained<NSCursor> {
            let rep = make_rep(width, height, 4, true, true, calibrated_rgb(), width, 8);
            let mut planes: [*mut u8; 5] = [std::ptr::null_mut(); 5];
            // SAFETY: AppKit writes at most five plane pointers.
            unsafe {
                rep.getBitmapDataPlanes(std::ptr::NonNull::new_unchecked(planes.as_mut_ptr()))
            };
            let plane_bytes = (width * height) as usize;
            for (idx, plane) in planes.iter().enumerate().take(4) {
                assert!(!plane.is_null());
                let fill = if idx == 1 {
                    plane1_fill
                } else {
                    (idx * 40) as u8
                };
                // SAFETY: Each plane holds `width * height` bytes.
                unsafe { std::ptr::write_bytes(*plane, fill, plane_bytes) };
            }
            cursor_with(
                &rep,
                NSSize::new(width as f64, height as f64),
                NSPoint::new(2.0, 2.0),
            )
        };
        let a = cursor_digest(&make_planar_cursor(0x11)).expect("fingerprint A");
        let b = cursor_digest(&make_planar_cursor(0xEE)).expect("fingerprint B");
        assert_ne!(a, b);
    }

    fn same_representation_and_hot_spot_with_different_logical_size_do_not_collide() {
        let pixels = 32isize;
        let make_sized_cursor = |logical: f64| -> Retained<NSCursor> {
            let rep = make_rep(
                pixels,
                pixels,
                4,
                true,
                false,
                calibrated_rgb(),
                pixels * 4,
                32,
            );
            bitmap_bytes(&rep, (pixels * pixels * 4) as usize).fill(0x7F);
            cursor_with(&rep, NSSize::new(logical, logical), NSPoint::new(8.0, 8.0))
        };
        let fp32 = cursor_digest(&make_sized_cursor(32.0)).expect("fingerprint 32");
        let fp64 = cursor_digest(&make_sized_cursor(64.0)).expect("fingerprint 64");
        assert_ne!(fp32, fp64);
    }

    fn modifying_larger_representation_of_pointing_hand_changes_fingerprint_and_shape() {
        let original = NSCursor::pointingHandCursor();
        let original_fp = cursor_digest(&original).expect("original fingerprint");
        assert_eq!(cursor_look(&original), "pointer");

        let image = original.image();
        let source_reps: Vec<Retained<NSBitmapImageRep>> = image
            .representations()
            .to_vec()
            .into_iter()
            .filter_map(|rep| {
                let object: &AnyObject = &rep;
                object
                    .downcast_ref::<NSBitmapImageRep>()
                    .map(|bitmap| bitmap.retain())
            })
            .collect();
        assert!(
            source_reps.len() >= 2,
            "Expected pointingHand to have at least 2 bitmap representations"
        );
        let largest_index = (0..source_reps.len())
            .max_by_key(|&i| source_reps[i].pixelsWide() * source_reps[i].pixelsHigh())
            .expect("largest rep");

        let cloned_image = NSImage::initWithSize(NSImage::alloc(), image.size());
        for (idx, src) in source_reps.iter().enumerate() {
            // SAFETY: A null planes pointer asks AppKit to allocate the pixel storage.
            let copy = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                src.pixelsWide(),
                src.pixelsHigh(),
                src.bitsPerSample(),
                src.samplesPerPixel(),
                src.hasAlpha(),
                src.isPlanar(),
                &src.colorSpaceName(),
                src.bitmapFormat(),
                src.bytesPerRow(),
                src.bitsPerPixel(),
            )
        }
        .expect("copied rep");
            let byte_count = (src.bytesPerRow() * src.pixelsHigh()) as usize;
            let src_ptr = src.bitmapData();
            assert!(!src_ptr.is_null());
            let dst = bitmap_bytes(&copy, byte_count);
            // SAFETY: Both buffers hold `byte_count` bytes.
            dst.copy_from_slice(unsafe { std::slice::from_raw_parts(src_ptr, byte_count) });
            if idx == largest_index {
                dst[0] ^= 0xFF;
            }
            cloned_image.addRepresentation(&copy);
        }

        let modified =
            NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &cloned_image, original.hotSpot());
        let modified_fp = cursor_digest(&modified).expect("modified fingerprint");
        assert_ne!(modified_fp, original_fp);
        assert_ne!(cursor_look(&modified), "pointer");
    }

    fn same_raw_bytes_with_srgb_and_display_p3_do_not_collide() {
        let (width, height) = (16isize, 16isize);
        let make_tagged_cursor = |color_space: &NSColorSpace| -> Retained<NSCursor> {
            let base = make_rep(
                width,
                height,
                4,
                true,
                false,
                calibrated_rgb(),
                width * 4,
                32,
            );
            let byte_count = (width * height * 4) as usize;
            for (i, byte) in bitmap_bytes(&base, byte_count).iter_mut().enumerate() {
                *byte = (i.wrapping_mul(29) ^ 0xA5) as u8;
            }
            let tagged = base
                .bitmapImageRepByRetaggingWithColorSpace(color_space)
                .expect("retagged rep");
            assert_eq!(
                tagged.colorSpaceName().to_string(),
                calibrated_rgb().to_string()
            );
            cursor_with(
                &tagged,
                NSSize::new(width as f64, height as f64),
                NSPoint::new(4.0, 4.0),
            )
        };
        let srgb = cursor_digest(&make_tagged_cursor(&NSColorSpace::sRGBColorSpace()))
            .expect("sRGB fingerprint");
        let p3 = cursor_digest(&make_tagged_cursor(&NSColorSpace::displayP3ColorSpace()))
            .expect("P3 fingerprint");
        assert_ne!(srgb, p3);
    }

    pub fn main() {
        let mtm = objc2::MainThreadMarker::new().expect("tests run on the main thread");
        let _app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        let tests: [(&str, fn()); 7] = [
        (
            "all_known_system_cursors_have_distinct_deterministic_fingerprints_and_expected_css_names",
            all_known_system_cursors_have_distinct_deterministic_fingerprints_and_expected_css_names,
        ),
        ("current_cursor_shape_returns_valid_shape", current_cursor_shape_returns_valid_shape),
        (
            "same_raw_bytes_with_different_color_space_do_not_collide",
            same_raw_bytes_with_different_color_space_do_not_collide,
        ),
        (
            "planar_bitmap_differing_only_in_plane1_does_not_collide",
            planar_bitmap_differing_only_in_plane1_does_not_collide,
        ),
        (
            "same_representation_and_hot_spot_with_different_logical_size_do_not_collide",
            same_representation_and_hot_spot_with_different_logical_size_do_not_collide,
        ),
        (
            "modifying_larger_representation_of_pointing_hand_changes_fingerprint_and_shape",
            modifying_larger_representation_of_pointing_hand_changes_fingerprint_and_shape,
        ),
        (
            "same_raw_bytes_with_srgb_and_display_p3_do_not_collide",
            same_raw_bytes_with_srgb_and_display_p3_do_not_collide,
        ),
    ];
        let filter: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .collect();
        let mut failed = 0;
        let mut ran = 0;
        for (name, test) in tests {
            if !filter.is_empty() && !filter.iter().any(|f| name.contains(f.as_str())) {
                continue;
            }
            ran += 1;
            match std::panic::catch_unwind(test) {
                Ok(()) => println!("test {name} ... ok"),
                Err(_) => {
                    println!("test {name} ... FAILED");
                    failed += 1;
                }
            }
        }
        println!("test result: {} passed; {failed} failed", ran - failed);
        if failed > 0 {
            std::process::exit(1);
        }
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    mac::main();
}
