//! Cursor shape capture: fingerprints of the system cursor image mapped to CSS cursor names.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::Message;
use objc2::{msg_send, sel, ClassType};
use objc2_app_kit::{NSBitmapImageRep, NSColorSpace, NSCursor};
use objc2_core_graphics::CGColorSpace;
use objc2_foundation::{NSData, NSObjectProtocol};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// FNV-1a style hasher mixing bytes one at a time and aligned 8-byte words at once.
struct Fingerprint {
    hash: u64,
}

impl Fingerprint {
    fn new() -> Fingerprint {
        Fingerprint { hash: FNV_OFFSET }
    }

    fn mix_byte(&mut self, byte: u8) {
        self.hash ^= u64::from(byte);
        self.hash = self.hash.wrapping_mul(FNV_PRIME);
    }

    fn mix_u64(&mut self, value: u64) {
        let mut v = value;
        for _ in 0..8 {
            self.mix_byte(v as u8);
            v >>= 8;
        }
    }

    fn mix_bytes(&mut self, bytes: &[u8]) {
        let aligned_end = bytes.len() & !7;
        let mut offset = 0;
        while offset < aligned_end {
            let mut word = [0u8; 8];
            word.copy_from_slice(&bytes[offset..offset + 8]);
            self.hash ^= u64::from_le_bytes(word);
            self.hash = self.hash.wrapping_mul(FNV_PRIME);
            offset += 8;
        }
        while offset < bytes.len() {
            self.hash ^= u64::from(bytes[offset]);
            self.hash = self.hash.wrapping_mul(FNV_PRIME);
            offset += 1;
        }
    }

    /// Mixes `height` rows of `row_bytes` bytes spaced `bytes_per_row` apart.
    ///
    /// # Safety
    ///
    /// `ptr` must be readable for `bytes_per_row * (height - 1) + row_bytes` bytes.
    unsafe fn mix_plane(
        &mut self,
        ptr: *const u8,
        row_bytes: isize,
        bytes_per_row: isize,
        height: isize,
    ) {
        if row_bytes <= 0 {
            return;
        }
        if row_bytes == bytes_per_row {
            let len = (row_bytes * height).max(0) as usize;
            // SAFETY: The caller guarantees the plane is readable.
            self.mix_bytes(unsafe { std::slice::from_raw_parts(ptr, len) });
        } else {
            for row in 0..height.max(0) {
                // SAFETY: The caller guarantees every row is readable.
                let row_ptr = unsafe { ptr.offset(row * bytes_per_row) };
                // SAFETY: As above.
                self.mix_bytes(unsafe { std::slice::from_raw_parts(row_ptr, row_bytes as usize) });
            }
        }
    }
}

fn data_bytes(data: &NSData) -> Vec<u8> {
    data.to_vec()
}

thread_local! {
    static COLOR_SPACE_HASH_CACHE: RefCell<Vec<(Retained<NSColorSpace>, u64)>> =
        const { RefCell::new(Vec::new()) };
}

fn color_space_fingerprint(cs: &NSColorSpace) -> u64 {
    let cached = COLOR_SPACE_HASH_CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(key, _)| key.isEqual(Some(cs)))
            .map(|(_, hash)| *hash)
    });
    if let Some(hash) = cached {
        return hash;
    }
    let mut fp = Fingerprint::new();
    fp.mix_u64(cs.colorSpaceModel().0 as i64 as u64);
    fp.mix_u64(cs.numberOfColorComponents() as i64 as u64);
    match cs
        .CGColorSpace()
        .and_then(|cg| CGColorSpace::name(Some(&cg)))
    {
        Some(name) => {
            fp.mix_byte(1);
            let utf8 = name.to_string();
            fp.mix_u64(utf8.len() as u64);
            for byte in utf8.bytes() {
                fp.mix_byte(byte);
            }
        }
        None => fp.mix_byte(0),
    }
    match cs.ICCProfileData() {
        Some(icc) => {
            fp.mix_byte(1);
            let bytes = data_bytes(&icc);
            fp.mix_u64(bytes.len() as u64);
            fp.mix_bytes(&bytes);
        }
        None => fp.mix_byte(0),
    }
    let hash = fp.hash;
    COLOR_SPACE_HASH_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.push((cs.retain(), hash));
    });
    hash
}

fn as_bitmap(rep: &objc2_app_kit::NSImageRep) -> Option<&NSBitmapImageRep> {
    let object: &AnyObject = rep;
    object.downcast_ref::<NSBitmapImageRep>()
}

fn bitmap_planes(rep: &NSBitmapImageRep) -> [*mut u8; 5] {
    let mut planes: [*mut u8; 5] = [std::ptr::null_mut(); 5];
    // SAFETY: AppKit writes at most five plane pointers into the array.
    unsafe {
        rep.getBitmapDataPlanes(std::ptr::NonNull::new_unchecked(planes.as_mut_ptr()));
    }
    planes
}

/// Content fingerprint of a cursor: hot spot, logical size and every bitmap representation
/// (geometry, format, color space and pixels), or the TIFF data when a representation is not a
/// readable bitmap. `None` when the image has no TIFF representation either.
pub fn cursor_fingerprint(cursor: &NSCursor) -> Option<u64> {
    let mut fp = Fingerprint::new();
    let hot_spot = cursor.hotSpot();
    fp.mix_u64((hot_spot.x + 0.0).to_bits());
    fp.mix_u64((hot_spot.y + 0.0).to_bits());
    let image = cursor.image();
    let image_size = image.size();
    fp.mix_u64((image_size.width + 0.0).to_bits());
    fp.mix_u64((image_size.height + 0.0).to_bits());

    let reps = image.representations();
    let reps: Vec<Retained<objc2_app_kit::NSImageRep>> = reps.to_vec();
    let mut all_readable_bitmaps = !reps.is_empty();
    if all_readable_bitmaps {
        for rep in &reps {
            let Some(bitmap) = as_bitmap(rep) else {
                all_readable_bitmaps = false;
                break;
            };
            if !(bitmap.pixelsWide() > 0
                && bitmap.pixelsHigh() > 0
                && bitmap.bitsPerPixel() > 0
                && !bitmap.bitmapData().is_null())
            {
                all_readable_bitmaps = false;
                break;
            }
            if bitmap.isPlanar() {
                let plane_count = bitmap.numberOfPlanes();
                if !(plane_count > 0 && plane_count <= 5) {
                    all_readable_bitmaps = false;
                    break;
                }
                let planes = bitmap_planes(bitmap);
                if planes[..plane_count as usize].iter().any(|p| p.is_null()) {
                    all_readable_bitmaps = false;
                    break;
                }
            }
        }
    }

    if all_readable_bitmaps {
        fp.mix_byte(1);
        fp.mix_u64(reps.len() as u64);
        for raw_rep in &reps {
            let Some(rep) = as_bitmap(raw_rep) else {
                continue;
            };
            let data = rep.bitmapData();
            if data.is_null() {
                continue;
            }
            fp.mix_u64(rep.pixelsWide() as i64 as u64);
            fp.mix_u64(rep.pixelsHigh() as i64 as u64);
            fp.mix_u64(rep.bitsPerPixel() as i64 as u64);
            fp.mix_u64(rep.bitsPerSample() as i64 as u64);
            fp.mix_u64(rep.samplesPerPixel() as i64 as u64);
            fp.mix_u64(rep.bitmapFormat().0 as u64);
            fp.mix_byte(u8::from(rep.isPlanar()));
            fp.mix_u64(rep.numberOfPlanes() as i64 as u64);
            let color_space_name = rep.colorSpaceName().to_string();
            fp.mix_u64(color_space_name.len() as u64);
            for byte in color_space_name.bytes() {
                fp.mix_byte(byte);
            }
            fp.mix_u64(color_space_fingerprint(&rep.colorSpace()));

            if rep.isPlanar() {
                let plane_count = rep.numberOfPlanes();
                let planes = bitmap_planes(rep);
                let bits_per_plane_pixel = if rep.bitsPerSample() > 0 {
                    rep.bitsPerSample()
                } else {
                    rep.bitsPerPixel()
                };
                let row_bytes = rep
                    .bytesPerRow()
                    .min((rep.pixelsWide() * bits_per_plane_pixel + 7) / 8);
                for (plane_index, plane) in
                    planes.iter().enumerate().take(plane_count.max(0) as usize)
                {
                    fp.mix_u64(plane_index as u64);
                    if !plane.is_null() {
                        // SAFETY: AppKit planes hold `bytesPerRow * pixelsHigh` bytes each.
                        unsafe {
                            fp.mix_plane(*plane, row_bytes, rep.bytesPerRow(), rep.pixelsHigh());
                        }
                    }
                }
            } else {
                let row_bytes = rep
                    .bytesPerRow()
                    .min((rep.pixelsWide() * rep.bitsPerPixel() + 7) / 8);
                // SAFETY: Meshed bitmap data holds `bytesPerRow * pixelsHigh` bytes.
                unsafe {
                    fp.mix_plane(data, row_bytes, rep.bytesPerRow(), rep.pixelsHigh());
                }
            }
        }
        return Some(fp.hash);
    }

    let tiff = image.TIFFRepresentation()?;
    fp.mix_byte(2);
    let bytes = data_bytes(&tiff);
    if !bytes.is_empty() {
        fp.mix_bytes(&bytes);
    }
    Some(fp.hash)
}

/// A class-level system cursor such as `+[NSCursor arrowCursor]`; `None` when AppKit returns nil
/// (it does off the main thread before the application object exists).
fn system_cursor(selector: Sel) -> Option<Retained<NSCursor>> {
    // SAFETY: Every selector passed here is a class method of NSCursor returning an NSCursor.
    unsafe { msg_send![NSCursor::class(), performSelector: selector] }
}

/// Fingerprints of the AppKit system cursors mapped to CSS cursor names (first name wins).
///
/// Built once; call first on the main thread so AppKit can vend the system cursors.
fn known_cursor_shapes() -> &'static HashMap<u64, &'static str> {
    static TABLE: OnceLock<HashMap<u64, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let pairs: [(Option<Retained<NSCursor>>, &'static str); 14] = [
            (system_cursor(sel!(arrowCursor)), "default"),
            (system_cursor(sel!(IBeamCursor)), "text"),
            (system_cursor(sel!(IBeamCursorForVerticalLayout)), "text"),
            (system_cursor(sel!(pointingHandCursor)), "pointer"),
            (system_cursor(sel!(openHandCursor)), "grab"),
            (system_cursor(sel!(closedHandCursor)), "grabbing"),
            (system_cursor(sel!(resizeLeftRightCursor)), "ew-resize"),
            (system_cursor(sel!(resizeLeftCursor)), "ew-resize"),
            (system_cursor(sel!(resizeRightCursor)), "ew-resize"),
            (system_cursor(sel!(resizeUpDownCursor)), "ns-resize"),
            (system_cursor(sel!(resizeUpCursor)), "ns-resize"),
            (system_cursor(sel!(resizeDownCursor)), "ns-resize"),
            (system_cursor(sel!(crosshairCursor)), "crosshair"),
            (
                system_cursor(sel!(operationNotAllowedCursor)),
                "not-allowed",
            ),
        ];
        let mut table = HashMap::with_capacity(pairs.len());
        for (cursor, name) in &pairs {
            let Some(fingerprint) = cursor.as_deref().and_then(cursor_fingerprint) else {
                continue;
            };
            table.entry(fingerprint).or_insert(*name);
        }
        table
    })
}

/// CSS cursor name of a cursor (`default` when unknown).
pub fn cursor_shape(cursor: &NSCursor) -> &'static str {
    let Some(fingerprint) = cursor_fingerprint(cursor) else {
        return "default";
    };
    known_cursor_shapes()
        .get(&fingerprint)
        .copied()
        .unwrap_or("default")
}

/// CSS cursor name of the cursor currently shown by the system.
#[allow(deprecated)]
pub fn current_cursor_shape() -> &'static str {
    match NSCursor::currentSystemCursor() {
        Some(current) => cursor_shape(&current),
        None => "default",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hasher_matches_reference_values() {
        let mut fp = Fingerprint::new();
        fp.mix_byte(b'a');
        assert_eq!(fp.hash, 0xaf63_dc4c_8601_ec8c);
        let mut words = Fingerprint::new();
        words.mix_bytes(&[1, 0, 0, 0, 0, 0, 0, 0, 7]);
        let mut manual = FNV_OFFSET ^ 1;
        manual = manual.wrapping_mul(FNV_PRIME);
        manual ^= 7;
        manual = manual.wrapping_mul(FNV_PRIME);
        assert_eq!(words.hash, manual);
    }
}
