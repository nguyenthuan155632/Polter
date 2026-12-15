//! Colors of the hub: ink-indigo surfaces with lilac, mint, amber and coral accents in the dark
//! appearance, and a paper counterpart in the light one. Every color follows the appearance it
//! is drawn in.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{NSAppearance, NSColor};

use crate::components::hub_theme;

/// Opaque sRGB color from `0xRRGGBB`.
pub(crate) fn rgb(hex: u32) -> Retained<NSColor> {
    let channel = |shift: u32| f64::from((hex >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), 1.0)
}

fn dynamic(light: u32, dark: u32) -> Retained<NSColor> {
    let (light, dark) = (rgb(light), rgb(dark));
    let provider = RcBlock::new(
        move |appearance: NonNull<NSAppearance>| -> NonNull<NSColor> {
            // SAFETY: AppKit passes a valid appearance for the duration of the call.
            let is_dark = hub_theme::is_dark(unsafe { appearance.as_ref() });
            let color: &NSColor = if is_dark { &dark } else { &light };
            NonNull::from(color)
        },
    );
    // SAFETY: the block returns a pointer to a color that it keeps retained for as long as the
    // dynamic color exists.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

macro_rules! palette {
    ($($(#[$doc:meta])* $name:ident = $light:literal, $dark:literal;)*) => {
        $(
            $(#[$doc])*
            pub(crate) fn $name() -> Retained<NSColor> {
                thread_local! {
                    static COLOR: Retained<NSColor> = dynamic($light, $dark);
                }
                COLOR.with(Clone::clone)
            }
        )*
    };
}

palette! {
    /// Window background.
    window = 0xf6f5ff, 0x0b0c14;
    /// Header and footer bands.
    band = 0xedebfb, 0x10111c;
    /// Card surface.
    card = 0xffffff, 0x141624;
    /// Raised surface: wells, neutral buttons, segmented tracks.
    raised = 0xf0eeff, 0x1c1f33;
    /// Raised surface under the pointer.
    raised_hover = 0xe5e2fb, 0x252943;
    /// Raised surface while pressed.
    raised_pressed = 0xd9d5f6, 0x2d3150;
    /// Hairlines and borders.
    hairline = 0xdcd9f3, 0x2a2e47;
    /// Primary text.
    text = 0x1b1a33, 0xecebff;
    /// Secondary text.
    secondary = 0x67668c, 0x9a9cc0;
    /// Inactive dots and glyphs.
    faint = 0xb1afcf, 0x565a80;
    /// Lilac-violet accent.
    accent = 0x6d5ae6, 0x9d8cff;
    /// Text and glyphs on an accent, mint or amber fill.
    on_accent = 0xffffff, 0x100f22;
    /// Positive / running.
    mint = 0x0c9a86, 0x5eead4;
    /// Warning.
    amber = 0xb9770e, 0xfbbf24;
    /// Danger.
    coral = 0xd63f59, 0xff7a85;
    /// Plate behind a QR code.
    qr_plate = 0xffffff, 0xf3f1ff;
    /// Top of the ghost mark gradient.
    ghost_top = 0x9a8bf5, 0xc9bfff;
    /// Bottom of the ghost mark gradient.
    ghost_bottom = 0x5a46d6, 0x8a76ff;
    /// Eyes of the ghost mark.
    ghost_eyes = 0xffffff, 0x0b0c14;
}
