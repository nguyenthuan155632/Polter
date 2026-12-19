//! Deterministic synthetic screen content as NV12 (BT.709, video range) pictures.
//!
//! Every scene is a pure function of the tick number, so the source of any tick can be drawn
//! again after the run to score the decoded stream against it.

/// One NV12 picture: a full-size luma plane and an interleaved half-size CbCr plane.
#[derive(Clone)]
pub struct Nv12 {
    pub width: usize,
    pub height: usize,
    pub luma: Vec<u8>,
    pub chroma: Vec<u8>,
}

impl Nv12 {
    pub fn new(width: usize, height: usize) -> Nv12 {
        Nv12 {
            width,
            height,
            luma: vec![16; width * height],
            chroma: vec![128; width * height / 2],
        }
    }
}

/// An RGB canvas used to draw content once before it is converted to NV12.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<[u8; 3]>,
}

impl Canvas {
    pub fn new(width: usize, height: usize, fill: [u8; 3]) -> Canvas {
        Canvas {
            width,
            height,
            rgb: vec![fill; width * height],
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: [u8; 3]) {
        for row in y.min(self.height)..(y + h).min(self.height) {
            let start = row * self.width;
            for px in &mut self.rgb[start + x.min(self.width)..start + (x + w).min(self.width)] {
                *px = color;
            }
        }
    }

    fn blend(&mut self, x: usize, y: usize, color: [u8; 3], coverage: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let px = &mut self.rgb[y * self.width + x];
        for c in 0..3 {
            let a = u32::from(coverage);
            px[c] = ((u32::from(px[c]) * (255 - a) + u32::from(color[c]) * a) / 255) as u8;
        }
    }

    /// Draws a text-like glyph for `code` with its cell's top-left corner at (`x`, `y`).
    fn glyph(&mut self, x: usize, y: usize, code: u32, color: [u8; 3]) {
        // Strokes on a 3x5 grid of nodes (2 px apart horizontally, 3 px vertically), picked from
        // a hash of the code: thin, high-contrast, irregular like small rendered text.
        let mut bits = hash(code.wrapping_mul(2_654_435_761));
        let nodes_x = [x + 1, x + 4, x + 7];
        let nodes_y = [y + 4, y + 7, y + 10, y + 13, y + 15];
        let mut segments = 0;
        for &node_y in &nodes_y {
            for col in 0..2 {
                if bits & 1 == 1 {
                    for px in nodes_x[col]..=nodes_x[col + 1] {
                        self.blend(px, node_y, color, 255);
                    }
                    segments += 1;
                }
                bits >>= 1;
            }
        }
        for row in 0..4 {
            for &node_x in &nodes_x {
                if bits & 1 == 1 {
                    for py in nodes_y[row]..=nodes_y[row + 1] {
                        self.blend(node_x, py, color, 255);
                        // A soft edge like grey-scale anti-aliasing.
                        self.blend(node_x + 1, py, color, 90);
                    }
                    segments += 1;
                }
                bits >>= 1;
            }
        }
        if segments < 3 {
            for py in nodes_y[0]..=nodes_y[4] {
                self.blend(nodes_x[1], py, color, 255);
            }
        }
    }

    /// Draws a run of glyphs; returns the x after the last one.
    pub fn text(&mut self, x: usize, y: usize, len: usize, seed: u32, color: [u8; 3]) -> usize {
        for i in 0..len {
            self.glyph(x + i * CELL_W, y, seed.wrapping_add(i as u32 * 7919), color);
        }
        x + len * CELL_W
    }

    fn to_nv12(&self) -> Nv12 {
        let mut out = Nv12::new(self.width, self.height);
        for (i, px) in self.rgb.iter().enumerate() {
            out.luma[i] = rgb_to_ycbcr(*px).0;
        }
        for cy in 0..self.height / 2 {
            for cx in 0..self.width / 2 {
                let mut sum = [0u32; 3];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let px = self.rgb[(cy * 2 + dy) * self.width + cx * 2 + dx];
                    for c in 0..3 {
                        sum[c] += u32::from(px[c]);
                    }
                }
                let avg = [(sum[0] / 4) as u8, (sum[1] / 4) as u8, (sum[2] / 4) as u8];
                let (_, cb, cr) = rgb_to_ycbcr(avg);
                out.chroma[cy * self.width + cx * 2] = cb;
                out.chroma[cy * self.width + cx * 2 + 1] = cr;
            }
        }
        out
    }
}

/// Width of a text cell in pixels.
pub const CELL_W: usize = 9;
/// Height of a text line in pixels (even, so chroma rows stay aligned when scrolling).
pub const LINE_H: usize = 18;

/// BT.709 video-range Y'CbCr of an sRGB-coded colour.
fn rgb_to_ycbcr(rgb: [u8; 3]) -> (u8, u8, u8) {
    let r = f32::from(rgb[0]) / 255.0;
    let g = f32::from(rgb[1]) / 255.0;
    let b = f32::from(rgb[2]) / 255.0;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) / 1.8556;
    let cr = (r - y) / 1.5748;
    (
        (16.0 + 219.0 * y).round() as u8,
        (128.0 + 224.0 * cb).round() as u8,
        (128.0 + 224.0 * cr).round() as u8,
    )
}

pub fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// Tileable value noise in 0..=1 with `octaves` octaves; the base lattice has `cells` cells
/// across the width.
fn value_noise(width: usize, height: usize, cells: usize, octaves: u32, seed: u32) -> Vec<f32> {
    let mut out = vec![0f32; width * height];
    let mut amplitude = 1.0f32;
    let mut total = 0.0f32;
    for octave in 0..octaves {
        let gx = cells << octave;
        let gy = (cells * height / width).max(1) << octave;
        let lattice = |ix: usize, iy: usize| {
            let v = hash(
                (ix % gx) as u32 ^ (((iy % gy) as u32) << 12) ^ seed.wrapping_add(octave * 977),
            );
            (v & 0xFFFF) as f32 / 65535.0
        };
        for y in 0..height {
            let fy = y as f32 * gy as f32 / height as f32;
            let iy = fy as usize;
            let ty = fy - iy as f32;
            let ty = ty * ty * (3.0 - 2.0 * ty);
            for x in 0..width {
                let fx = x as f32 * gx as f32 / width as f32;
                let ix = fx as usize;
                let tx = fx - ix as f32;
                let tx = tx * tx * (3.0 - 2.0 * tx);
                let top = lattice(ix, iy) * (1.0 - tx) + lattice(ix + 1, iy) * tx;
                let bottom = lattice(ix, iy + 1) * (1.0 - tx) + lattice(ix + 1, iy + 1) * tx;
                out[y * width + x] += amplitude * (top * (1.0 - ty) + bottom * ty);
            }
        }
        total += amplitude;
        amplitude *= 0.55;
    }
    for v in &mut out {
        *v /= total;
    }
    out
}

/// A photo-like colourful texture.
fn photo(width: usize, height: usize, seed: u32) -> Canvas {
    let a = value_noise(width, height, 6, 6, seed);
    let b = value_noise(width, height, 4, 5, seed ^ 0x55);
    let c = value_noise(width, height, 24, 3, seed ^ 0xAA);
    let mut canvas = Canvas::new(width, height, [0, 0, 0]);
    for i in 0..width * height {
        let detail = (c[i] - 0.5) * 0.5;
        let r = (a[i] * 1.3 - 0.15 + detail).clamp(0.0, 1.0);
        let g = (b[i] * 1.2 - 0.1 + detail * 0.8).clamp(0.0, 1.0);
        let bl = ((a[i] + b[i]) * 0.6 - 0.1 + detail).clamp(0.0, 1.0);
        canvas.rgb[i] = [(r * 255.0) as u8, (g * 255.0) as u8, (bl * 255.0) as u8];
    }
    canvas
}

const DARK_BG: [u8; 3] = [30, 30, 30];
const PALETTE: [[u8; 3]; 7] = [
    [212, 212, 212],
    [197, 134, 192],
    [106, 153, 85],
    [220, 220, 170],
    [86, 156, 214],
    [206, 145, 120],
    [244, 71, 71],
];

/// Draws `lines` lines of coloured code-like text on a dark background.
fn draw_code(canvas: &mut Canvas, x0: usize, y0: usize, cols: usize, lines: usize, seed: u32) {
    for line in 0..lines {
        let y = y0 + line * LINE_H;
        let h = hash(seed ^ (line as u32).wrapping_mul(31));
        // Line number gutter.
        canvas.text(x0, y, 4, line as u32 * 13, [110, 118, 129]);
        if h.is_multiple_of(7) {
            continue;
        }
        let mut x = x0 + 6 * CELL_W + ((h >> 3) % 5) as usize * 2 * CELL_W;
        let limit = x0 + cols * CELL_W;
        let mut token = 0u32;
        while x < limit {
            let t = hash(h ^ token.wrapping_mul(97));
            let len = 2 + (t % 9) as usize;
            if x + len * CELL_W > limit || (t >> 8).is_multiple_of(11) && token > 2 {
                break;
            }
            let color = PALETTE[((t >> 4) % PALETTE.len() as u32) as usize];
            x = canvas.text(x, y, len, t, color) + CELL_W;
            token += 1;
        }
    }
}

/// Draws an application window: title bar plus dark text on a white page.
fn draw_window(canvas: &mut Canvas, x: usize, y: usize, w: usize, h: usize, seed: u32) {
    canvas.fill_rect(x, y, w, h, [252, 252, 252]);
    canvas.fill_rect(x, y, w, 28, [226, 226, 226]);
    for (i, color) in [[255, 95, 87], [254, 188, 46], [40, 200, 64]]
        .iter()
        .enumerate()
    {
        canvas.fill_rect(x + 12 + i * 20, y + 8, 12, 12, *color);
    }
    canvas.text(x + w / 2 - 60, y + 6, 14, seed, [60, 60, 60]);
    let lines = (h - 44) / LINE_H;
    for line in 0..lines {
        let t = hash(seed ^ (line as u32 * 131));
        let len = ((w - 40) / CELL_W).min(20 + (t % 70) as usize);
        let color = if t.is_multiple_of(9) {
            [0, 102, 204]
        } else {
            [24, 24, 24]
        };
        canvas.text(x + 20, y + 40 + line * LINE_H, len, t, color);
    }
    // Border.
    canvas.fill_rect(x, y, w, 1, [160, 160, 160]);
    canvas.fill_rect(x, y + h - 1, w, 1, [160, 160, 160]);
    canvas.fill_rect(x, y, 1, h, [160, 160, 160]);
    canvas.fill_rect(x + w - 1, y, 1, h, [160, 160, 160]);
}

/// Copies rows `src_y..src_y + rows` of a wrapped source into `dst` at `dst_y`, both NV12;
/// the source is read with wrap-around in both directions from (`src_x`, `src_y`).
fn blit_wrapped(dst: &mut Nv12, src: &Nv12, src_x: usize, src_y: usize) {
    let w = dst.width;
    for row in 0..dst.height {
        let sy = (src_y + row) % src.height;
        copy_row_wrapped(
            &mut dst.luma[row * w..(row + 1) * w],
            &src.luma[sy * src.width..(sy + 1) * src.width],
            src_x % src.width,
        );
    }
    for row in 0..dst.height / 2 {
        let sy = (src_y / 2 + row) % (src.height / 2);
        copy_row_wrapped(
            &mut dst.chroma[row * w..(row + 1) * w],
            &src.chroma[sy * src.width..(sy + 1) * src.width],
            (src_x & !1) % src.width,
        );
    }
}

fn copy_row_wrapped(dst: &mut [u8], src: &[u8], offset: usize) {
    let first = (src.len() - offset).min(dst.len());
    dst[..first].copy_from_slice(&src[offset..offset + first]);
    let mut done = first;
    while done < dst.len() {
        let n = (dst.len() - done).min(src.len());
        dst[done..done + n].copy_from_slice(&src[..n]);
        done += n;
    }
}

/// Copies `src` into `dst` with its top-left corner at even (`x`, `y`), clipped.
fn blit_at(dst: &mut Nv12, src: &Nv12, x: usize, y: usize) {
    let (x, y) = (x & !1, y & !1);
    let w = src.width.min(dst.width.saturating_sub(x));
    for row in 0..src.height.min(dst.height.saturating_sub(y)) {
        let d = (y + row) * dst.width + x;
        dst.luma[d..d + w].copy_from_slice(&src.luma[row * src.width..row * src.width + w]);
    }
    for row in 0..(src.height / 2).min((dst.height - y) / 2) {
        let d = (y / 2 + row) * dst.width + x;
        dst.chroma[d..d + w].copy_from_slice(&src.chroma[row * src.width..row * src.width + w]);
    }
}

/// Kind of synthetic content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneKind {
    /// Coloured code in a terminal/editor scrolling line by line, with pauses.
    Terminal,
    /// A text window dragged over a detailed desktop, with pauses.
    Drag,
    /// Full-screen motion, every pixel changing every frame.
    Video,
    /// Fast scrolling text that stops and stays still (settle after motion).
    Settle,
}

impl SceneKind {
    pub const ALL: [SceneKind; 4] = [
        SceneKind::Terminal,
        SceneKind::Drag,
        SceneKind::Video,
        SceneKind::Settle,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SceneKind::Terminal => "terminal",
            SceneKind::Drag => "drag",
            SceneKind::Video => "video",
            SceneKind::Settle => "settle",
        }
    }

    pub fn parse(name: &str) -> Option<SceneKind> {
        SceneKind::ALL.into_iter().find(|s| s.name() == name)
    }

    /// Length of the scene in seconds.
    pub fn seconds(self) -> f64 {
        match self {
            SceneKind::Terminal => 8.0,
            SceneKind::Drag => 6.0,
            SceneKind::Video => 5.0,
            SceneKind::Settle => 5.0,
        }
    }
}

/// A scene ready to be drawn at any tick.
pub struct Scene {
    pub kind: SceneKind,
    pub fps: u32,
    width: usize,
    height: usize,
    /// Scrolling document, desktop background or first video layer.
    base: Nv12,
    /// Dragged window or second video layer.
    overlay: Option<Nv12>,
}

/// Lines scrolled per second while a terminal scrolls.
const SCROLL_LINES_PER_SEC: f64 = 30.0;

impl Scene {
    pub fn new(kind: SceneKind, width: usize, height: usize, fps: u32) -> Scene {
        let (base, overlay) = match kind {
            SceneKind::Terminal | SceneKind::Settle => {
                let lines = 400;
                let mut canvas = Canvas::new(width, lines * LINE_H, DARK_BG);
                let cols = (width - 16) / CELL_W;
                draw_code(&mut canvas, 8, 0, cols, lines, kind as u32 + 1);
                (canvas.to_nv12(), None)
            }
            SceneKind::Drag => {
                let mut desktop = photo(width, height, 7);
                // Desktop icons with labels and a static terminal window.
                for i in 0..(height / 110) {
                    let y = 20 + i * 110;
                    desktop.fill_rect(width - 110, y, 64, 64, [70 + (i as u8 * 20), 140, 200]);
                    desktop.fill_rect(width - 124, y + 70, 92, 18, [40, 40, 40]);
                    desktop.text(width - 122, y + 70, 10, i as u32 * 3, [250, 250, 250]);
                }
                let tw = width / 3;
                let th = height / 2;
                desktop.fill_rect(40, height - th - 40, tw, th, DARK_BG);
                draw_code(
                    &mut desktop,
                    48,
                    height - th - 32,
                    (tw - 16) / CELL_W,
                    (th - 16) / LINE_H,
                    5,
                );
                let ww = (width * 2 / 5) & !1;
                let wh = (height * 9 / 20) & !1;
                let mut window = Canvas::new(ww, wh, [0, 0, 0]);
                draw_window(&mut window, 0, 0, ww, wh, 11);
                (desktop.to_nv12(), Some(window.to_nv12()))
            }
            SceneKind::Video => (
                photo(width, height, 21).to_nv12(),
                Some(photo(width, height, 42).to_nv12()),
            ),
        };
        Scene {
            kind,
            fps,
            width,
            height,
            base,
            overlay,
        }
    }

    pub fn ticks(&self) -> u64 {
        (self.kind.seconds() * f64::from(self.fps)).round() as u64
    }

    fn seconds(&self, tick: u64) -> f64 {
        tick as f64 / f64::from(self.fps)
    }

    /// Content state of a tick; a tick shows new content when its state differs from the one
    /// before (the capture only delivers changed pictures).
    pub fn state(&self, tick: u64) -> u64 {
        let t = self.seconds(tick);
        match self.kind {
            SceneKind::Terminal => {
                // 0.6 s of scrolling at 30 lines/s, then 1.4 s still.
                let cycle = (t / 2.0).floor();
                let within = t - cycle * 2.0;
                let per_cycle = 0.6 * SCROLL_LINES_PER_SEC;
                let lines = cycle * per_cycle + (within.min(0.6) * SCROLL_LINES_PER_SEC).floor();
                lines as u64
            }
            SceneKind::Settle => {
                // 1.5 s of fast scrolling (one line per frame at 60 fps), then still.
                (t.min(1.5) * 60.0).floor() as u64
            }
            SceneKind::Drag => {
                // 1.2 s of dragging, then 0.8 s still.
                let cycle = (t / 2.0).floor();
                let within = (t - cycle * 2.0).min(1.2);
                ((cycle * 1.2 + within) * 1000.0).round() as u64
            }
            SceneKind::Video => tick,
        }
    }

    /// Draws the content of `state` into `out`.
    pub fn draw(&self, state: u64, out: &mut Nv12) {
        match self.kind {
            SceneKind::Terminal | SceneKind::Settle => {
                blit_wrapped(out, &self.base, 0, state as usize * LINE_H);
            }
            SceneKind::Drag => {
                out.luma.copy_from_slice(&self.base.luma);
                out.chroma.copy_from_slice(&self.base.chroma);
                let window = self.overlay.as_ref().expect("drag window");
                // Moving time in seconds drives a Lissajous path.
                let s = state as f64 / 1000.0;
                let span_x = (self.width - window.width) as f64;
                let span_y = (self.height - window.height) as f64;
                let x = span_x * (0.5 + 0.45 * (s * 1.7).sin());
                let y = span_y * (0.5 + 0.45 * (s * 1.1 + 0.6).cos());
                blit_at(out, window, x as usize, y as usize);
            }
            SceneKind::Video => {
                let a = &self.base;
                let b = self.overlay.as_ref().expect("second layer");
                let t = state as usize;
                // Two layers panning in different directions at changing speed, blended 3:1.
                let ax = (t * 6 + t * t / 40) % self.width;
                let ay = (t * 4) % self.height;
                let bx = (self.width * 4 - (t * 9) % self.width) % self.width;
                let by = (t * 2 + t * t / 90) % self.height;
                let mut layer = Nv12::new(self.width, self.height);
                blit_wrapped(out, a, ax, ay);
                blit_wrapped(&mut layer, b, bx, by);
                for (o, l) in out.luma.iter_mut().zip(&layer.luma) {
                    *o = ((u16::from(*o) * 3 + u16::from(*l)) / 4) as u8;
                }
                for (o, l) in out.chroma.iter_mut().zip(&layer.chroma) {
                    *o = ((u16::from(*o) * 3 + u16::from(*l)) / 4) as u8;
                }
            }
        }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_convert_to_video_range() {
        assert_eq!(rgb_to_ycbcr([0, 0, 0]), (16, 128, 128));
        assert_eq!(rgb_to_ycbcr([255, 255, 255]), (235, 128, 128));
    }

    #[test]
    fn scenes_are_deterministic() {
        let scene = Scene::new(SceneKind::Terminal, 320, 180, 60);
        let mut a = Nv12::new(320, 180);
        let mut b = Nv12::new(320, 180);
        scene.draw(scene.state(40), &mut a);
        scene.draw(scene.state(40), &mut b);
        assert_eq!(a.luma, b.luma);
        assert_eq!(a.chroma, b.chroma);
        // It scrolls at the start of a cycle and stands still in the pause.
        assert_ne!(scene.state(1), scene.state(10));
        assert_eq!(scene.state(70), scene.state(100));
    }
}
