//! AVIF, JPEG XL and animated PNG, behind a small C interface. Pixels are handed to the
//! caller one frame at a time and copied there, so no allocation crosses the boundary.
use std::ffi::c_void;
use std::io::Cursor;

/// Bump when the interface changes; the program refuses a library that disagrees.
const ABI: u32 = 1;
const MAX_PIXELS: u64 = 300_000_000;
const MAX_ANIM_BYTES: usize = 768 << 20;

type Result<T> = std::result::Result<T, String>;

struct Frame {
    bgra: Vec<u8>,
    delay_ms: u32,
}

struct Image {
    width: u32,
    height: u32,
    frames: Vec<Frame>,
    has_alpha: bool,
}

impl Image {
    fn still(width: u32, height: u32, bgra: Vec<u8>, has_alpha: bool) -> Self {
        Image { width, height, frames: vec![Frame { bgra, delay_ms: 0 }], has_alpha }
    }
}

type Sink = unsafe extern "C" fn(ctx: *mut c_void, width: u32, height: u32, has_alpha: u8, delay_ms: u32, bgra: *const u8, len: usize);

#[no_mangle]
pub extern "C" fn fv_abi() -> u32 {
    ABI
}

/// Decode `kind` (1 AVIF, 2 JPEG XL, 3 APNG). Returns 0, or the length of the message
/// written to `error`.
///
/// # Safety
/// `data` and `error` must be valid for `len` and `capacity` bytes.
#[no_mangle]
pub unsafe extern "C" fn fv_decode(kind: u32, data: *const u8, len: usize, ctx: *mut c_void, sink: Sink, error: *mut u8, capacity: usize) -> usize {
    let data = std::slice::from_raw_parts(data, len);
    let decoded = match kind {
        1 => avif(data),
        2 => jxl(data),
        3 => apng(data),
        _ => Err("unknown format".into()),
    };
    match decoded {
        Ok(image) => {
            for f in image.frames {
                sink(ctx, image.width, image.height, image.has_alpha as u8, f.delay_ms, f.bgra.as_ptr(), f.bgra.len());
            }
            0
        }
        Err(e) => {
            let n = e.len().min(capacity);
            std::ptr::copy_nonoverlapping(e.as_ptr(), error, n);
            n.max(1)
        }
    }
}

/// Dimensions of a JPEG XL file without rendering it. Returns 1 on success.
///
/// # Safety
/// `data` must be valid for `len` bytes, `width` and `height` writable.
#[no_mangle]
pub unsafe extern "C" fn fv_jxl_size(data: *const u8, len: usize, width: *mut u32, height: *mut u32) -> u8 {
    let data = std::slice::from_raw_parts(data, len);
    match jxl_oxide::JxlImage::builder().read(Cursor::new(data)) {
        Ok(image) => {
            *width = image.width();
            *height = image.height();
            1
        }
        Err(_) => 0,
    }
}

fn check_size(w: u64, h: u64) -> Result<()> {
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
        return Err(format!("unsupported image size {w}x{h}"));
    }
    Ok(())
}

/// Gray, gray+alpha, RGB or RGBA (8 bit) to BGRA. Returns whether alpha is present.
fn to_bgra(mut raw: Vec<u8>, pixels: usize, channels: usize) -> Result<(Vec<u8>, bool)> {
    if !(1..=4).contains(&channels) || raw.len() < pixels * channels {
        return Err("unexpected pixel data".into());
    }
    if channels == 4 {
        raw.truncate(pixels * 4);
        for p in raw.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
        return Ok((raw, true));
    }
    let mut out = vec![255u8; pixels * 4];
    let pairs = out.chunks_exact_mut(4).zip(raw.chunks_exact(channels));
    match channels {
        1 => pairs.for_each(|(o, i)| o[..3].fill(i[0])),
        2 => pairs.for_each(|(o, i)| {
            o[..3].fill(i[0]);
            o[3] = i[1];
        }),
        _ => pairs.for_each(|(o, i)| {
            o[0] = i[2];
            o[1] = i[1];
            o[2] = i[0];
        }),
    }
    Ok((out, channels == 2))
}

fn png_reader(data: &[u8]) -> Result<png::Reader<Cursor<&[u8]>>> {
    let mut d = png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: 1 << 31 });
    d.set_transformations(png::Transformations::normalize_to_color8());
    d.set_ignore_text_chunk(true);
    d.read_info().map_err(|e| e.to_string())
}

/// Animated PNG: every frame composited onto a full-size canvas.
fn apng(data: &[u8]) -> Result<Image> {
    let mut r = png_reader(data)?;
    let (w, h) = (r.info().width, r.info().height);
    check_size(w as u64, h as u64)?;
    let count = r.info().animation_control.map_or(1, |a| a.num_frames) as usize;
    let channels = r.output_color_type().0.samples();
    let mut raw = vec![0; r.output_buffer_size().ok_or("png too large")?];
    let (cw, ch) = (w as usize, h as usize);
    let mut canvas = vec![0u8; cw * ch * 4];
    let (mut frames, mut bytes) = (Vec::new(), 0usize);
    for _ in 0..count {
        let out = r.next_frame(&mut raw).map_err(|e| e.to_string())?;
        // A default image that is not part of the animation carries no frame control.
        let Some(fc) = r.info().frame_control else { continue };
        let (fw, fh) = (out.width as usize, out.height as usize);
        let (fx, fy) = (fc.x_offset as usize, fc.y_offset as usize);
        if fx + fw > cw || fy + fh > ch {
            return Err("apng frame outside the canvas".into());
        }
        let (bgra, _) = to_bgra(raw[..out.buffer_size()].to_vec(), fw * fh, channels)?;
        let before = (fc.dispose_op == png::DisposeOp::Previous).then(|| canvas.clone());
        for y in 0..fh {
            let dst = &mut canvas[((fy + y) * cw + fx) * 4..][..fw * 4];
            let src = &bgra[y * fw * 4..][..fw * 4];
            if fc.blend_op == png::BlendOp::Source {
                dst.copy_from_slice(src);
            } else {
                for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    let a = s[3] as u32;
                    if a == 255 {
                        d.copy_from_slice(s);
                    } else if a > 0 {
                        let da = d[3] as u32;
                        let oa = a * 255 + da * (255 - a);
                        for c in 0..3 {
                            d[c] = ((s[c] as u32 * a * 255 + d[c] as u32 * da * (255 - a)) / oa) as u8;
                        }
                        d[3] = (oa / 255) as u8;
                    }
                }
            }
        }
        let den = if fc.delay_den == 0 { 100 } else { fc.delay_den as u32 };
        let delay_ms = (fc.delay_num as u32 * 1000 / den).max(20);
        bytes += canvas.len();
        let complete = bytes <= MAX_ANIM_BYTES;
        if complete || frames.is_empty() {
            frames.push(Frame { bgra: canvas.clone(), delay_ms });
        }
        match fc.dispose_op {
            png::DisposeOp::Background => {
                for y in 0..fh {
                    canvas[((fy + y) * cw + fx) * 4..][..fw * 4].fill(0);
                }
            }
            png::DisposeOp::Previous => canvas = before.unwrap_or(canvas),
            png::DisposeOp::None => {}
        }
        if !complete {
            break;
        }
    }
    if frames.is_empty() {
        return Err("apng has no frames".into());
    }
    let alpha = frames[0].bgra.chunks_exact(4).any(|p| p[3] != 255);
    Ok(Image { width: w, height: h, frames, has_alpha: alpha })
}

/// AVIF through the pure-Rust AV1 decoder.
fn avif(data: &[u8]) -> Result<Image> {
    use zenpixels::PixelFormat as F;
    let px = zenavif::decode(data).map_err(|e| e.to_string())?;
    let (w, h) = (px.width(), px.height());
    check_size(w as u64, h as u64)?;
    let raw = px.copy_to_contiguous_bytes();
    let n = w as usize * h as usize;
    let fmt = px.descriptor().format;
    let eight = |bytes: Vec<u8>, channels: usize| to_bgra(bytes, n, channels);
    // 16-bit samples keep their high byte.
    let high = |bytes: &[u8]| -> Vec<u8> { bytes.chunks_exact(2).map(|c| c[1]).collect() };
    let (bgra, alpha) = match fmt {
        F::Rgb8 => eight(raw, 3)?,
        F::Rgba8 => eight(raw, 4)?,
        F::Gray8 => eight(raw, 1)?,
        F::GrayA8 => eight(raw, 2)?,
        F::Rgb16 => eight(high(&raw), 3)?,
        F::Rgba16 => eight(high(&raw), 4)?,
        F::Gray16 => eight(high(&raw), 1)?,
        F::GrayA16 => eight(high(&raw), 2)?,
        F::Bgra8 => (raw, true),
        F::Rgbx8 | F::Bgrx8 => {
            let mut v = raw;
            v.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            if fmt == F::Rgbx8 {
                v.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            }
            (v, false)
        }
        other => return Err(format!("unsupported avif pixel format {other:?}")),
    };
    let alpha = alpha && bgra.chunks_exact(4).any(|p| p[3] != 255);
    Ok(Image::still(w, h, bgra, alpha))
}

/// JPEG XL through jxl-oxide, rendered to sRGB.
fn jxl(data: &[u8]) -> Result<Image> {
    use jxl_oxide::{EnumColourEncoding, JxlImage, RenderingIntent};
    let mut image = JxlImage::builder().read(Cursor::new(data)).map_err(|e| e.to_string())?;
    check_size(image.width() as u64, image.height() as u64)?;
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let fb = image.render_frame(0).map_err(|e| e.to_string())?.image_all_channels();
    let (w, h, c) = (fb.width(), fb.height(), fb.channels());
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let raw: Vec<u8> = fb.buf().iter().map(|&v| q(v)).collect();
    let (bgra, alpha) = to_bgra(raw, w * h, c)?;
    let alpha = alpha && bgra.chunks_exact(4).any(|p| p[3] != 255);
    Ok(Image::still(w as u32, h as u32, bgra, alpha))
}
