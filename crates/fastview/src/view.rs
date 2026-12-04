//! Zoom/pan math and the SIMD blit into the window buffer.
use fast_image_resize::images::{CroppedImageMut, Image as FirImage, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use fastview_core::decode::Image;

pub const BACKGROUND: u32 = 0x0018_1818;

#[derive(Clone, Copy, PartialEq)]
pub enum Zoom {
    Fit,
    Scale(f64),
}

#[derive(Clone, Copy)]
pub struct View {
    pub zoom: Zoom,
    /// Image point shown at the window center.
    pub center: (f64, f64),
}

impl View {
    pub fn fit() -> Self {
        View { zoom: Zoom::Fit, center: (0.0, 0.0) }
    }

    /// Fit never enlarges small images.
    pub fn scale(&self, win: (u32, u32), img: (u32, u32)) -> f64 {
        match self.zoom {
            Zoom::Fit => (win.0 as f64 / img.0 as f64).min(win.1 as f64 / img.1 as f64).min(1.0),
            Zoom::Scale(s) => s,
        }
    }

    /// Center, clamped so the image cannot be dragged away; small images stay centered.
    pub fn clamped_center(&self, win: (u32, u32), img: (u32, u32)) -> (f64, f64) {
        let s = self.scale(win, img);
        let axis = |c: f64, win: u32, img: u32| {
            let half = win as f64 / s / 2.0;
            if self.zoom == Zoom::Fit || half * 2.0 >= img as f64 {
                img as f64 / 2.0
            } else {
                c.clamp(half, img as f64 - half)
            }
        };
        (axis(self.center.0, win.0, img.0), axis(self.center.1, win.1, img.1))
    }

    /// Zoom to `new_scale`, keeping the image point under `at` (window pixels) in place.
    pub fn zoom_at(&mut self, new_scale: f64, at: (f64, f64), win: (u32, u32), img: (u32, u32)) {
        let s = self.scale(win, img);
        let c = self.clamped_center(win, img);
        let off = (at.0 - win.0 as f64 / 2.0, at.1 - win.1 as f64 / 2.0);
        let point = (c.0 + off.0 / s, c.1 + off.1 / s);
        let new_scale = new_scale.clamp(0.02, 64.0);
        self.zoom = Zoom::Scale(new_scale);
        self.center = (point.0 - off.0 / new_scale, point.1 - off.1 / new_scale);
        self.center = self.clamped_center(win, img);
    }
}

/// Paints into the window buffer. Holds no memory between frames.
#[derive(Default)]
pub struct Painter;

impl Painter {
    pub fn paint(&mut self, buf: &mut [u32], win: (u32, u32), image: Option<&Image>, frame: usize, view: View) {
        buf.fill(BACKGROUND);
        let Some(image) = image else { return };
        let img = (image.width, image.height);
        let s = view.scale(win, img);
        let c = view.clamped_center(win, img);
        // Where the whole image would land, then the part inside the window.
        let origin = (win.0 as f64 / 2.0 - c.0 * s, win.1 as f64 / 2.0 - c.1 * s);
        let span = |o: f64, len: u32, win: u32| {
            let a = o.round().clamp(0.0, win as f64) as u32;
            let b = (o + len as f64 * s).round().clamp(0.0, win as f64) as u32;
            (a, b.saturating_sub(a))
        };
        let (dx, dw) = span(origin.0, img.0, win.0);
        let (dy, dh) = span(origin.1, img.1, win.1);
        if dw == 0 || dh == 0 || buf.len() < win.0 as usize * win.1 as usize {
            return;
        }
        let left = ((dx as f64 - origin.0) / s).clamp(0.0, img.0 as f64 - 1.0);
        let top = ((dy as f64 - origin.1) / s).clamp(0.0, img.1 as f64 - 1.0);
        let width = (dw as f64 / s).min(img.0 as f64 - left);

        let pixels = &image.frames[frame.min(image.frames.len() - 1)].bgra;
        let Ok(src) = ImageRef::new(img.0, img.1, pixels, PixelType::U8x4) else { return };
        // Hard pixel edges when magnified, area-aware bilinear otherwise.
        let alg = if s >= 2.0 { ResizeAlg::Nearest } else { ResizeAlg::Convolution(FilterType::Bilinear) };

        // SAFETY: u32 to u8 view of the same memory; length scaled accordingly.
        let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), win.0 as usize * win.1 as usize * 4) };
        let rows = &mut bytes[dy as usize * win.0 as usize * 4..(dy + dh) as usize * win.0 as usize * 4];
        // Split the output into horizontal bands and scale them on separate threads.
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        let bands = if dw as u64 * dh as u64 > 400_000 { threads.min(dh as usize / 32).max(1) } else { 1 };
        let band_rows = (dh as usize).div_ceil(bands);
        std::thread::scope(|scope| {
            for (i, chunk) in rows.chunks_mut(band_rows * win.0 as usize * 4).enumerate() {
                let y0 = (i * band_rows) as u32;
                let h = (chunk.len() / (win.0 as usize * 4)) as u32;
                let mut job = move || {
                    let Ok(mut dst) = FirImage::from_slice_u8(win.0, h, chunk, PixelType::U8x4) else { return };
                    let Ok(mut part) = CroppedImageMut::new(&mut dst, dx, 0, dw, h) else { return };
                    let options = ResizeOptions::new()
                        .resize_alg(alg)
                        .crop(left, top + y0 as f64 / s, width, h as f64 / s)
                        .use_alpha(image.has_alpha);
                    let _ = Resizer::new().resize(&src, &mut part, &options);
                };
                if bands == 1 {
                    job();
                } else {
                    scope.spawn(job);
                }
            }
        });

        for y in dy as usize..(dy + dh) as usize {
            let row = &mut buf[y * win.0 as usize + dx as usize..][..dw as usize];
            if image.has_alpha {
                for (x, o) in row.iter_mut().enumerate() {
                    let check = if ((x + dx as usize) / 12 + y / 12) % 2 == 0 { 0x99 } else { 0x66 };
                    let [b, g, r, a] = o.to_le_bytes();
                    let a = a as u32;
                    let mix = |v: u8| (v as u32 * a + check * (255 - a) + 127) / 255;
                    *o = mix(r) << 16 | mix(g) << 8 | mix(b);
                }
            } else {
                // The high byte is unused by every backend; keep it zero.
                row.iter_mut().for_each(|o| *o &= 0x00FF_FFFF);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_shrinks_but_never_enlarges() {
        let v = View::fit();
        assert_eq!(v.scale((100, 100), (400, 200)), 0.25);
        assert_eq!(v.scale((100, 100), (10, 10)), 1.0);
    }

    #[test]
    fn zoom_keeps_point_under_cursor() {
        let (win, img) = ((100, 100), (1000, 1000));
        let mut v = View { zoom: Zoom::Scale(1.0), center: (500.0, 500.0) };
        v.zoom_at(2.0, (75.0, 50.0), win, img);
        assert_eq!(v.center.0 + (75.0 - 50.0) / 2.0, 525.0);
    }
}
