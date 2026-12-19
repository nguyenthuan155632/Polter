//! The colour scene: saturated coloured text on dark and coloured backgrounds scrolling like a
//! terminal, next to a still panel of dark gradients, drawn in RGB so that every pixel format is
//! converted from the same 4:4:4 source.

use crate::formats::{Format, Planes};
use crate::scenes::{hash, Canvas, CELL_W, LINE_H};

/// Backgrounds of the blocks of lines: dark, coloured and light, like editor themes.
const BACKGROUNDS: [[u8; 3]; 8] = [
    [30, 30, 30],
    [0, 43, 54],
    [88, 24, 69],
    [0, 70, 40],
    [20, 30, 90],
    [110, 20, 20],
    [253, 246, 227],
    [39, 40, 34],
];

/// Saturated syntax colours.
const INKS: [[u8; 3]; 10] = [
    [255, 80, 80],
    [80, 255, 80],
    [90, 160, 255],
    [255, 90, 255],
    [255, 230, 60],
    [60, 230, 230],
    [255, 150, 40],
    [197, 134, 192],
    [220, 0, 0],
    [0, 0, 220],
];

/// Lines per background block.
const BLOCK_LINES: usize = 10;
/// Lines of the scrolling document.
const DOC_LINES: usize = 400;

/// The scene, ready to be converted to any format.
pub struct ColourScene {
    pub width: usize,
    pub height: usize,
    pub fps: u32,
    /// Width of the scrolling document; the gradient panel fills the rest.
    doc_width: usize,
    doc: Canvas,
    panel: Canvas,
}

/// The scene in one format.
pub struct ColourPlanes {
    doc: Planes,
    panel: Planes,
}

fn ramp(canvas: &mut Canvas, y0: usize, rows: usize, from: [u8; 3], to: [u8; 3]) {
    let w = canvas.width;
    for row in y0..(y0 + rows).min(canvas.height) {
        for x in 0..w {
            // Mostly horizontal, a little vertical: diagonal bands like a wallpaper gradient.
            let t = (x as f32 / (w - 1) as f32) * 0.8 + ((row - y0) as f32 / rows as f32) * 0.2;
            let mut px = [0u8; 3];
            for c in 0..3 {
                px[c] = (f32::from(from[c]) + (f32::from(to[c]) - f32::from(from[c])) * t).round()
                    as u8;
            }
            canvas.rgb[row * w + x] = px;
        }
    }
}

impl ColourScene {
    pub fn new(width: usize, height: usize, fps: u32) -> ColourScene {
        let doc_width = (width * 3 / 4) & !15;
        let mut doc = Canvas::new(doc_width, DOC_LINES * LINE_H, BACKGROUNDS[0]);
        for line in 0..DOC_LINES {
            let block = line / BLOCK_LINES;
            let background = BACKGROUNDS[block % BACKGROUNDS.len()];
            let y = line * LINE_H;
            doc.fill_rect(0, y, doc_width, LINE_H, background);
            let light = background.iter().map(|&c| u32::from(c)).sum::<u32>() > 600;
            let h = hash(0xC010 ^ (line as u32).wrapping_mul(31));
            doc.text(8, y, 4, line as u32 * 13, [110, 118, 129]);
            let mut x = 8 + 6 * CELL_W + ((h >> 3) % 5) as usize * 2 * CELL_W;
            let limit = doc_width - 8;
            let mut token = 0u32;
            while x < limit {
                let t = hash(h ^ token.wrapping_mul(97));
                let len = 2 + (t % 9) as usize;
                if x + len * CELL_W > limit {
                    break;
                }
                let mut ink = INKS[((t >> 4) % INKS.len() as u32) as usize];
                if light {
                    ink = [ink[0] / 2, ink[1] / 2, ink[2] / 2];
                }
                // Now and then a highlighted token: coloured text on a coloured box.
                if (t >> 12).is_multiple_of(9) {
                    let boxed = INKS[((t >> 16) % INKS.len() as u32) as usize];
                    doc.fill_rect(x, y + 2, len * CELL_W, LINE_H - 2, boxed);
                    ink = [255 - boxed[0], 255 - boxed[1], 255 - boxed[2]];
                }
                x = doc.text(x, y, len, t, ink) + CELL_W;
                token += 1;
            }
        }
        let panel_width = width - doc_width;
        let mut panel = Canvas::new(panel_width, height, [0, 0, 0]);
        let third = height / 3;
        ramp(&mut panel, 0, third, [0, 0, 0], [48, 48, 48]);
        ramp(&mut panel, third, third, [10, 0, 30], [40, 10, 70]);
        ramp(
            &mut panel,
            third * 2,
            height - third * 2,
            [0, 20, 30],
            [0, 60, 70],
        );
        ColourScene {
            width,
            height,
            fps,
            doc_width,
            doc,
            panel,
        }
    }

    /// Lines scrolled at a tick: 0.6 s of scrolling at 30 lines/s, then 1.4 s still.
    pub fn state(&self, tick: u64) -> u64 {
        let t = tick as f64 / f64::from(self.fps);
        let cycle = (t / 2.0).floor();
        let within = t - cycle * 2.0;
        (cycle * 18.0 + (within.min(0.6) * 30.0).floor()) as u64
    }

    /// The scene converted to `format`.
    pub fn planes(&self, format: Format) -> ColourPlanes {
        ColourPlanes {
            doc: Planes::from_rgb(format, self.doc_width, self.doc.height, &self.doc.rgb),
            panel: Planes::from_rgb(format, self.panel.width, self.height, &self.panel.rgb),
        }
    }
}

impl ColourPlanes {
    /// Writes row `row` of plane `plane` of the picture of `state` into `out`.
    pub fn fill(&self, state: u64, plane: usize, row: usize, out: &mut [u8]) {
        let step = self.doc.row_step(plane);
        let doc_row = (state as usize * LINE_H) / step + row;
        let left = self.doc.row(plane, doc_row);
        let right = self.panel.row(plane, row);
        out[..left.len()].copy_from_slice(left);
        out[left.len()..left.len() + right.len()].copy_from_slice(right);
    }
}
