//! Layout constants and pure layout math of the hub window.

use objc2_foundation::{NSPoint, NSRect};

/// Rectangle as (x, y, width, height).
pub type Rect4 = (f64, f64, f64, f64);

/// Window content width.
pub const WINDOW_WIDTH: f64 = 500.0;
/// Content height before the first fit.
pub const INITIAL_HEIGHT: f64 = 420.0;
/// Minimum content height.
pub const MIN_HEIGHT: f64 = 400.0;
/// Largest height the window grows to by itself.
pub const MAX_AUTO_HEIGHT: f64 = 620.0;
/// Largest height the user can resize to.
pub const MAX_MANUAL_HEIGHT: f64 = 680.0;
/// Height of the header band, which also holds the window buttons.
pub const TITLEBAR_HEIGHT: f64 = 44.0;
/// Side of the plate behind the QR code.
pub const QR_BADGE_SIZE: f64 = 112.0;
/// Margin between the plate's edge and the QR code.
pub const QR_PLATE_INSET: f64 = 10.0;
/// QR bitmap side in pixels.
pub const QR_CANVAS_SIZE: f64 = 352.0;
/// Minimum width of the Connect / Show / Wake pills.
pub const ACTION_PILL_MIN_WIDTH: f64 = 88.0;

/// Lit signal bars for a latency (or the path kind when unknown).
pub fn signal_bar_count(is_relayed: bool, latency_ms: Option<i64>) -> usize {
    if let Some(ms) = latency_ms {
        return if ms < 60 {
            3
        } else if ms < 150 {
            2
        } else {
            1
        };
    }
    if is_relayed {
        2
    } else {
        3
    }
}

/// Rectangles (x, y, width, height) of the three signal bars.
pub fn signal_bar_rects() -> [(f64, f64, f64, f64); 3] {
    let mut out = [(0.0, 0.0, 0.0, 0.0); 3];
    for (idx, slot) in out.iter_mut().enumerate() {
        *slot = (idx as f64 * 4.0, 0.0, 2.5, (4 + idx * 3) as f64);
    }
    out
}

/// True when `p` lies inside `r` (origin inclusive, far edge exclusive).
pub fn rect_contains(r: NSRect, p: NSPoint) -> bool {
    p.x >= r.origin.x
        && p.x < r.origin.x + r.size.width
        && p.y >= r.origin.y
        && p.y < r.origin.y + r.size.height
}

/// Top and bottom gradient alphas of a tinted button.
pub fn modern_gradient_alphas(pressed: bool, hovering: bool) -> (f64, f64) {
    let top = if pressed {
        0.85
    } else if hovering {
        0.96
    } else {
        1.0
    };
    let bottom = if pressed {
        0.78
    } else if hovering {
        0.86
    } else {
        0.90
    };
    (top, bottom)
}

/// Horizontal padding of a button.
pub fn modern_h_pad(icon: bool, compact: bool) -> f64 {
    if icon {
        0.0
    } else if compact {
        11.0
    } else {
        14.0
    }
}

/// Minimum button width that fits the widest title and icons.
pub fn stable_width_target(
    max_text_width: f64,
    max_leading_width: f64,
    max_trailing_width: f64,
    spacing: f64,
    h_pad: f64,
    min_width: f64,
) -> f64 {
    let leading = if max_leading_width > 0.0 {
        max_leading_width.ceil() + spacing
    } else {
        0.0
    };
    let trailing = if max_trailing_width > 0.0 {
        max_trailing_width.ceil() + spacing
    } else {
        0.0
    };
    min_width.max(max_text_width + leading + trailing + h_pad * 2.0 + 2.0)
}

/// Outcome of fitting the window to its content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HeightFit {
    /// Leave the window alone.
    Keep,
    /// Resize the content to this height.
    Resize(f64),
}

/// Decides the new content height for `desired` content.
pub fn fit_window_height(
    desired: f64,
    screen_visible_height: Option<f64>,
    current_content_height: f64,
    last_target_height: f64,
    user_resized: bool,
) -> HeightFit {
    let screen_cap = screen_visible_height.unwrap_or(760.0) - 48.0;
    let max_auto = MAX_AUTO_HEIGHT.min(INITIAL_HEIGHT.max(screen_cap));
    let clamped = desired.ceil().max(MIN_HEIGHT).min(max_auto);
    if user_resized && clamped < current_content_height {
        return HeightFit::Keep;
    }
    if (clamped - current_content_height).abs() < 2.0 || (clamped - last_target_height).abs() < 1.0
    {
        return HeightFit::Keep;
    }
    HeightFit::Resize(clamped)
}

/// Content height clamp used by the UI test harness when resizing.
pub fn clamp_manual_height(raw: f64) -> f64 {
    raw.clamp(MIN_HEIGHT, MAX_MANUAL_HEIGHT)
}

/// X positions of the close, minimize and zoom buttons.
pub const TRAFFIC_LIGHT_X: [f64; 3] = [18.0, 38.0, 58.0];
/// Distance from the window top to the traffic lights' centers.
pub const TRAFFIC_LIGHT_CENTER_FROM_TOP: f64 = 24.0;

/// Y origin of a traffic light of `button_height` in a superview of `superview_height`.
pub fn traffic_light_y(superview_flipped: bool, superview_height: f64, button_height: f64) -> f64 {
    let target_top = TRAFFIC_LIGHT_CENTER_FROM_TOP - button_height * 0.5;
    if superview_flipped {
        target_top
    } else {
        2.0_f64.max(superview_height - target_top - button_height)
    }
}

/// Natural window content height from the scroll content and footer heights.
pub fn natural_content_height(scroll_content_height: f64, footer_fitting_height: f64) -> f64 {
    let footer = 44.0_f64.max(footer_fitting_height + 1.0);
    scroll_content_height + TITLEBAR_HEIGHT + footer
}

/// True for modules of the three 7x7 finder patterns of a `q`-module QR code.
pub fn qr_is_finder(x: usize, y: usize, q: usize) -> bool {
    (x < 7 && y < 7) || (x + 7 >= q && y < 7) || (x < 7 && y + 7 >= q)
}

/// Bounding box (min_x, min_y, side) of dark modules, when it is a square of at least 21.
pub fn qr_crop(size: usize, dark: impl Fn(usize, usize) -> bool) -> Option<(usize, usize, usize)> {
    let (mut min_x, mut max_x, mut min_y, mut max_y) =
        (size as isize, -1isize, size as isize, -1isize);
    for y in 0..size {
        for x in 0..size {
            if dark(x, y) {
                let (xi, yi) = (x as isize, y as isize);
                min_x = min_x.min(xi);
                max_x = max_x.max(xi);
                min_y = min_y.min(yi);
                max_y = max_y.max(yi);
            }
        }
    }
    let q = max_x - min_x + 1;
    if q < 21 || q != max_y - min_y + 1 {
        return None;
    }
    Some((min_x as usize, min_y as usize, q as usize))
}

/// Bottom-up rectangle (x, y, w, h) of a non-finder module at column `x`, row `y` (top-down).
pub fn qr_module_rect(x: usize, y: usize, q: usize) -> (f64, f64, f64, f64) {
    let m = QR_CANVAS_SIZE / q as f64;
    let overlap = 0.25;
    (
        x as f64 * m - overlap * 0.5,
        (q - 1 - y) as f64 * m - overlap * 0.5,
        m + overlap,
        m + overlap,
    )
}

/// Rounded corner of a finder pattern that faces outward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OuterCorner {
    /// Top-left finder.
    TopLeft,
    /// Top-right finder.
    TopRight,
    /// Bottom-left finder.
    BottomLeft,
}

/// The three finder patterns: module origin (x, y top-down) and outward corner.
pub fn qr_finders(q: usize) -> [(usize, usize, OuterCorner); 3] {
    [
        (0, 0, OuterCorner::TopLeft),
        (q - 7, 0, OuterCorner::TopRight),
        (0, q - 7, OuterCorner::BottomLeft),
    ]
}

/// Ring and core rectangles (bottom-up, x, y, w, h) of a finder at module (fx, fy).
pub fn qr_finder_rects(fx: usize, fy: usize, q: usize) -> (Rect4, Rect4) {
    let m = QR_CANVAS_SIZE / q as f64;
    let bx = fx as f64 * m;
    let by = (q - fy - 7) as f64 * m;
    (
        (bx + 0.5 * m, by + 0.5 * m, 6.0 * m, 6.0 * m),
        (bx + 2.0 * m, by + 2.0 * m, 3.0 * m, 3.0 * m),
    )
}
