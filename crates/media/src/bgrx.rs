//! The BGRX picture rule shared by the Linux and Windows pixel buffers.

/// The part of a `width` x `height` BGRX picture with rows of `stride` bytes that fits in `len`
/// bytes: (width, height, stride).
pub(crate) fn fitted(
    width: usize,
    height: usize,
    stride: usize,
    len: usize,
) -> (usize, usize, usize) {
    let stride = stride.max(width.saturating_mul(4));
    let rows = if stride == 0 {
        0
    } else if len >= stride.saturating_mul(height) {
        height
    } else {
        // The last row only needs `width * 4` bytes.
        (len.saturating_sub(width * 4) / stride + 1).min(height)
    };
    let width = if len < width * 4 { 0 } else { width };
    (width, if width == 0 { 0 } else { rows }, stride)
}
