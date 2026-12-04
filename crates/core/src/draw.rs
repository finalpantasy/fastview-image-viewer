//! Anti-aliased markup and text on BGRA buffers: the same code paints the on-screen overlay
//! and flattens into the file on save.
use noto_sans_mono_bitmap::{get_raster, get_raster_width, FontWeight, RasterHeight};

pub struct Canvas<'a> {
    pub px: &'a mut [u8],
    pub width: usize,
    pub height: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Pen,
    Marker,
    Arrow,
    Box,
    Text,
}

#[derive(Clone, Debug)]
pub struct Shape {
    pub tool: Tool,
    /// Red, green, blue.
    pub color: [u8; 3],
    /// Stroke width, or text height, in image pixels.
    pub width: f32,
    /// Image coordinates. Pen and marker: the path. Arrow and box: start and end. Text: top left.
    pub points: Vec<(f32, f32)>,
    pub text: String,
}

const FONT: RasterHeight = RasterHeight::Size24;

/// Width in pixels of `text` drawn `height` tall.
pub fn text_width(text: &str, height: f32) -> f32 {
    (text.chars().count() * get_raster_width(FontWeight::Regular, FONT)) as f32 * height / FONT.val() as f32
}

impl Canvas<'_> {
    fn blend(&mut self, x: usize, y: usize, rgb: [u8; 3], a: f32) {
        let p = &mut self.px[(y * self.width + x) * 4..][..4];
        let a = (a.clamp(0.0, 1.0) * 256.0) as u32;
        for (d, s) in p[..3].iter_mut().zip([rgb[2], rgb[1], rgb[0]]) {
            *d = ((s as u32 * a + *d as u32 * (256 - a)) >> 8) as u8;
        }
        // Painting on a transparent area makes it opaque there.
        p[3] = ((255 * a + p[3] as u32 * (256 - a)) >> 8) as u8;
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: [u8; 3], a: f32) {
        for yy in y.max(0)..(y + h).min(self.height as i32) {
            for xx in x.max(0)..(x + w).min(self.width as i32) {
                self.blend(xx as usize, yy as usize, rgb, a);
            }
        }
    }

    /// Capsules along every segment, merged as one coverage mask so a translucent stroke
    /// does not darken where it crosses itself.
    fn path(&mut self, segments: &[((f32, f32), (f32, f32))], radius: f32, rgb: [u8; 3], alpha: f32) {
        let r = radius.max(0.5);
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(a, b) in segments {
            x0 = x0.min(a.0.min(b.0) - r - 1.0);
            y0 = y0.min(a.1.min(b.1) - r - 1.0);
            x1 = x1.max(a.0.max(b.0) + r + 1.0);
            y1 = y1.max(a.1.max(b.1) + r + 1.0);
        }
        let clamp = |v: f32, max: usize| (v.max(0.0) as usize).min(max);
        let (bx, by) = (clamp(x0, self.width), clamp(y0, self.height));
        let bw = clamp(x1.ceil(), self.width).saturating_sub(bx);
        let bh = clamp(y1.ceil(), self.height).saturating_sub(by);
        if bw == 0 || bh == 0 {
            return;
        }
        let mut mask = vec![0u8; bw * bh];
        for &(a, b) in segments {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len2 = dx * dx + dy * dy;
            let sx = clamp(a.0.min(b.0) - r - 1.0, self.width).max(bx);
            let ex = clamp(a.0.max(b.0) + r + 2.0, self.width).min(bx + bw);
            let sy = clamp(a.1.min(b.1) - r - 1.0, self.height).max(by);
            let ey = clamp(a.1.max(b.1) + r + 2.0, self.height).min(by + bh);
            for y in sy..ey {
                for x in sx..ex {
                    let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                    let t = if len2 > 0.0 { ((px * dx + py * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                    let d = (px - t * dx).hypot(py - t * dy);
                    let cover = ((r - d + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
                    let m = &mut mask[(y - by) * bw + (x - bx)];
                    *m = (*m).max(cover);
                }
            }
        }
        for y in 0..bh {
            for x in 0..bw {
                let m = mask[y * bw + x];
                if m > 0 {
                    self.blend(bx + x, by + y, rgb, alpha * m as f32 / 255.0);
                }
            }
        }
    }

    /// Text with its top left at `at`, `height` pixels tall.
    pub fn text(&mut self, at: (f32, f32), text: &str, height: f32, rgb: [u8; 3]) {
        let k = height.max(6.0) / FONT.val() as f32;
        let advance = get_raster_width(FontWeight::Regular, FONT);
        for (i, c) in text.chars().enumerate() {
            let Some(glyph) = get_raster(c, FontWeight::Regular, FONT).or_else(|| get_raster('?', FontWeight::Regular, FONT)) else {
                continue;
            };
            let rows: Vec<&[u8]> = glyph.rows().collect();
            let left = at.0 + (i * advance) as f32 * k;
            let sample = |x: usize, y: usize| rows.get(y).and_then(|r| r.get(x)).map_or(0.0, |&v| v as f32);
            let (w, h) = ((glyph.width() as f32 * k).ceil() as i32, (rows.len() as f32 * k).ceil() as i32);
            for dy in 0..h {
                let y = at.1 as i32 + dy;
                if y < 0 || y >= self.height as i32 {
                    continue;
                }
                for dx in 0..w {
                    let x = left as i32 + dx;
                    if x < 0 || x >= self.width as i32 {
                        continue;
                    }
                    // Bilinear sample of the glyph bitmap.
                    let u = ((dx as f32 + 0.5) / k - 0.5).max(0.0);
                    let v = ((dy as f32 + 0.5) / k - 0.5).max(0.0);
                    let (u0, v0) = (u as usize, v as usize);
                    let (fu, fv) = (u - u0 as f32, v - v0 as f32);
                    let top = sample(u0, v0) * (1.0 - fu) + sample(u0 + 1, v0) * fu;
                    let bottom = sample(u0, v0 + 1) * (1.0 - fu) + sample(u0 + 1, v0 + 1) * fu;
                    let a = (top * (1.0 - fv) + bottom * fv) / 255.0;
                    if a > 0.0 {
                        self.blend(x as usize, y as usize, rgb, a);
                    }
                }
            }
        }
    }

    /// Draw `shape` with image coordinates mapped to `origin + point * scale`.
    pub fn shape(&mut self, shape: &Shape, scale: f32, origin: (f32, f32)) {
        let map = |p: (f32, f32)| (origin.0 + p.0 * scale, origin.1 + p.1 * scale);
        let pts: Vec<(f32, f32)> = shape.points.iter().map(|&p| map(p)).collect();
        let (Some(&first), Some(&last)) = (pts.first(), pts.last()) else { return };
        let r = shape.width * scale / 2.0;
        match shape.tool {
            Tool::Pen | Tool::Marker => {
                let mut segments: Vec<_> = pts.windows(2).map(|w| (w[0], w[1])).collect();
                if segments.is_empty() {
                    segments.push((first, first));
                }
                let (r, alpha) = if shape.tool == Tool::Marker { (r * 4.0, 0.4) } else { (r, 1.0) };
                self.path(&segments, r, shape.color, alpha);
            }
            Tool::Arrow => {
                let (dx, dy) = (last.0 - first.0, last.1 - first.1);
                let head = (r * 7.0).min(dx.hypot(dy) * 0.6);
                let angle = dy.atan2(dx);
                let wing = |side: f32| (last.0 - head * (angle + side).cos(), last.1 - head * (angle + side).sin());
                self.path(&[(first, last), (wing(0.5), last), (wing(-0.5), last)], r, shape.color, 1.0);
            }
            Tool::Box => {
                let (a, b, c, d) = (first, (last.0, first.1), last, (first.0, last.1));
                self.path(&[(a, b), (b, c), (c, d), (d, a)], r, shape.color, 1.0);
            }
            Tool::Text => self.text(first, &shape.text, shape.width * scale, shape.color),
        }
    }
}
