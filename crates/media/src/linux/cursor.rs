//! Cursor shapes on Linux. X11 names its cursors after the cursor theme (`left_ptr`, `xterm`,
//! `hand2`, or CSS names in newer themes); those names map to the CSS cursor names the viewer
//! knows. On wlroots compositors the shape is not available to clients, so the cursor is drawn
//! into the video instead.

use std::sync::Mutex;

static LAST_SHAPE: Mutex<&'static str> = Mutex::new("default");

/// Records the shape the newest capture reported.
pub(crate) fn note_shape(shape: &'static str) {
    *LAST_SHAPE.lock().unwrap_or_else(|p| p.into_inner()) = shape;
}

/// CSS cursor name of the cursor last reported by a capture (`default` when none runs).
pub fn sample_cursor() -> &'static str {
    *LAST_SHAPE.lock().unwrap_or_else(|p| p.into_inner())
}

/// FNV-1a fingerprint of a cursor image with its size and hot spot.
pub(crate) fn image_fingerprint(
    width: u16,
    height: u16,
    xhot: u16,
    yhot: u16,
    argb: &[u32],
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut fold = |bytes: &[u8]| {
        for b in bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for v in [width, height, xhot, yhot] {
        fold(&v.to_le_bytes());
    }
    for px in argb {
        fold(&px.to_le_bytes());
    }
    hash
}

/// CSS cursor name of an unnamed X cursor: the core cursor font glyphs in their default
/// black and white, which X servers without a cursor theme show.
pub(crate) fn css_from_core_cursor(fingerprint: u64) -> &'static str {
    match fingerprint {
        0xd28b_84d2_9fa8_f208 => "text",
        0x25a3_1807_98f1_17d8 | 0x2241_6568_0093_97b5 => "pointer",
        0xdd85_6cd8_9b33_0e7c | 0x9361_08ce_b0a0_b07e | 0x3d8c_decc_2248_5b0d => "ew-resize",
        0x3ace_4c8d_a215_a654 | 0x9d65_44b6_9e6f_3835 | 0x8542_09d0_6860_a9ee => "ns-resize",
        0x1ede_f418_09f6_84c8 | 0x2cf8_f4e6_774f_06e0 => "nwse-resize",
        0x89a1_df84_29ce_87a3 | 0x1467_764e_e302_25fb => "nesw-resize",
        0x1c42_9e71_f318_49c1 => "move",
        0x8a9b_e0da_9dad_4156 => "wait",
        0xb2e3_9590_7c75_d530 | 0x62f7_6f1c_d10a_4fd1 | 0xdc1d_ec14_3e31_6168 => "crosshair",
        0x9b68_d009_9cb5_d275 | 0x95ea_607c_722f_6a9d => "not-allowed",
        _ => "default",
    }
}

/// CSS cursor name of an X cursor theme name (`default` when unknown).
pub fn css_from_xcursor_name(name: &str) -> &'static str {
    match name {
        "text" | "xterm" | "ibeam" | "vertical-text" => "text",
        "pointer"
        | "hand1"
        | "hand2"
        | "pointing_hand"
        | "e29285e634086352946a0e7090d73106"
        | "9d800788f1b08800ae810202380a0822" => "pointer",
        "ew-resize"
        | "col-resize"
        | "sb_h_double_arrow"
        | "h_double_arrow"
        | "size_hor"
        | "split_h"
        | "left_side"
        | "right_side"
        | "e-resize"
        | "w-resize"
        | "028006030e0e7ebffc7f7070c0600140"
        | "14fef782d02440884392942c11205230" => "ew-resize",
        "ns-resize"
        | "row-resize"
        | "sb_v_double_arrow"
        | "v_double_arrow"
        | "size_ver"
        | "split_v"
        | "top_side"
        | "bottom_side"
        | "n-resize"
        | "s-resize"
        | "00008160000006810000408080010102"
        | "2870a09082c103050810ffdffffe0204" => "ns-resize",
        "nwse-resize"
        | "size_fdiag"
        | "fd_double_arrow"
        | "top_left_corner"
        | "bottom_right_corner"
        | "nw-resize"
        | "se-resize"
        | "c7088f0f3e6c8088236ef8e1e3e70000" => "nwse-resize",
        "nesw-resize"
        | "size_bdiag"
        | "bd_double_arrow"
        | "top_right_corner"
        | "bottom_left_corner"
        | "ne-resize"
        | "sw-resize"
        | "fcf1c3c7cd4491d801f1e1c78f100000" => "nesw-resize",
        "move"
        | "fleur"
        | "all-scroll"
        | "size_all"
        | "4498f0e0c1937ffe01fd06f973665830"
        | "9081237383d90e509aa00f00170e968f" => "move",
        "wait" | "watch" | "clock" => "wait",
        "progress"
        | "left_ptr_watch"
        | "half-busy"
        | "08e8e1c95fe2fc01f976f1e063a24ccd"
        | "3ecb610c1bf2410f44200f48c40d3599" => "progress",
        "crosshair" | "cross" | "tcross" | "cross_reverse" | "diamond_cross" => "crosshair",
        "not-allowed"
        | "no-drop"
        | "crossed_circle"
        | "forbidden"
        | "circle"
        | "03b6e0fcb3499374a867c041f52298f0" => "not-allowed",
        "grab" | "openhand" | "5aca4d189052212118709018842178c0" => "grab",
        "grabbing"
        | "closedhand"
        | "dnd-move"
        | "dnd-none"
        | "208530c400c041818281048008011002" => "grabbing",
        _ => "default",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_names_map_to_css() {
        assert_eq!(css_from_xcursor_name("left_ptr"), "default");
        assert_eq!(css_from_xcursor_name("xterm"), "text");
        assert_eq!(css_from_xcursor_name("hand2"), "pointer");
        assert_eq!(css_from_xcursor_name("sb_h_double_arrow"), "ew-resize");
        assert_eq!(css_from_xcursor_name("bottom_right_corner"), "nwse-resize");
        assert_eq!(css_from_xcursor_name("fleur"), "move");
        assert_eq!(css_from_xcursor_name("watch"), "wait");
        assert_eq!(css_from_xcursor_name(""), "default");
        assert_eq!(css_from_xcursor_name("something-new"), "default");
    }
}
