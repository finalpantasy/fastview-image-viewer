//! All decoders produce BGRA8 (softbuffer's native 0xXXRRGGBB on little endian).
use std::fs;
use std::io::Cursor;
use std::sync::Arc;
use std::path::Path;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;

#[cfg(target_os = "macos")]
use crate::os_macos as os;
#[cfg(windows)]
use crate::os_windows as os;

pub type Result<T> = std::result::Result<T, String>;

/// Largest image we will allocate (pixels). Guards against decompression bombs.
const MAX_PIXELS: u64 = 300_000_000;
/// Animation memory cap; later frames are dropped past it.
const MAX_ANIM_BYTES: usize = 768 << 20;

pub struct Frame {
    pub bgra: Vec<u8>,
    pub delay_ms: u32,
}

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<Frame>,
    pub has_alpha: bool,
    /// False while only the first frame of an animation has been decoded.
    pub complete: bool,
    /// Set for animated GIFs: the file bytes, so the viewer can stream later frames.
    pub stream: Option<Arc<Vec<u8>>>,
}

impl Image {
    pub fn bytes(&self) -> usize {
        self.frames.iter().map(|f| f.bgra.len()).sum()
    }
    pub(crate) fn still(width: u32, height: u32, bgra: Vec<u8>, has_alpha: bool) -> Self {
        Image { width, height, frames: vec![Frame { bgra, delay_ms: 0 }], has_alpha, complete: true, stream: None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Jpeg,
    Png,
    Gif,
    Webp,
    Bmp,
    /// Long tail handled by the OS (HEIC, AVIF, JXL, TIFF, ICO, RAW).
    Os(&'static str),
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Jpeg => "jpeg",
            Format::Png => "png",
            Format::Gif => "gif",
            Format::Webp => "webp",
            Format::Bmp => "bmp",
            Format::Os(n) => n,
        }
    }
}

const OS_EXTS: &[&str] = &[
    "heic", "heif", "avif", "jxl", "tif", "tiff", "ico", "dng", "cr2", "cr3", "nef", "arw", "raf", "orf", "rw2",
];

/// Extensions shown when browsing a folder.
pub fn is_supported_path(p: &Path) -> bool {
    let Some(ext) = p.extension().and_then(|e| e.to_str()) else { return false };
    let ext = ext.to_ascii_lowercase();
    matches!(ext.as_str(), "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "gif" | "webp" | "bmp" | "dib" | "avif" | "jxl")
        || matches!(ext.as_str(), "heic" | "heif")
        || (cfg!(any(windows, target_os = "macos")) && OS_EXTS.contains(&ext.as_str()))
}

/// Content sniffing first (agents often write wrong extensions), then extension.
pub fn sniff(head: &[u8], path: &Path) -> Format {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Format::Jpeg;
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Format::Png;
    }
    if head.starts_with(b"GIF8") {
        return Format::Gif;
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Format::Webp;
    }
    if head.starts_with(b"BM") {
        return Format::Bmp;
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return match &head[8..12] {
            b"avif" | b"avis" => Format::Os("avif"),
            b"crx " => Format::Os("cr3"),
            _ => Format::Os("heic"),
        };
    }
    if head.starts_with(&[0xFF, 0x0A]) || head.starts_with(b"\0\0\0\x0cJXL ") {
        return Format::Os("jxl");
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    Format::Os(OS_EXTS.iter().find(|e| **e == ext).copied().unwrap_or("unknown"))
}

fn check_size(w: u64, h: u64) -> Result<()> {
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
        return Err(format!("unsupported image size {w}x{h}"));
    }
    Ok(())
}

/// Decode a file. For animations, `first` receives the first frame as soon as it is ready.
pub fn decode_file(path: &Path, first: &mut dyn FnMut(Image)) -> Result<Image> {
    let data = fs::read(path).map_err(|e| e.to_string())?;
    let format = sniff(&data[..data.len().min(32)], path);
    let primary = match format {
        Format::Jpeg => jpeg_icc(&data).map(managed),
        Format::Png => png_animated(&data).or_else(|_| png_icc(&data).map(managed)),
        Format::Gif => gif_anim(Arc::new(data)),
        Format::Webp => webp(&data, first),
        Format::Bmp => bmp(&data),
        // WIC leaves TIFF orientation to the caller, and a TIFF file is itself the tag block.
        Format::Os("tiff" | "tif") => return os_decode(path).map(|i| oriented(i, exif_orientation(&data))),
        Format::Os("avif") => avif(&data),
        Format::Os("jxl") => jxl(&data),
        Format::Os(kind) => return os_decode_with_preview(path, &data, kind, first),
    };
    // Anything the fast path rejects gets a second chance with the OS codec.
    primary.or_else(|e| os_decode(path).map_err(|_| e))
}

fn managed((mut image, icc): (Image, Option<Vec<u8>>)) -> Image {
    if let Some(icc) = icc {
        image.frames.iter_mut().for_each(|f| crate::color::to_srgb(&mut f.bgra, &icc));
    }
    image
}

fn oriented(image: Image, o: u16) -> Image {
    if o <= 1 {
        return image;
    }
    crate::edit::transformed(&image, o)
}

/// One still picture in the file's own color space (for saving), and whether the file is
/// animated (which we refuse to rewrite).
pub(crate) fn still_unmanaged(path: &Path, data: &[u8]) -> Result<(Image, bool)> {
    Ok(match sniff(&data[..data.len().min(32)], path) {
        Format::Jpeg => (jpeg_icc(data)?.0, false),
        Format::Png => (png_icc(data)?.0, png_reader(data)?.info().animation_control.is_some()),
        Format::Webp => {
            if image_webp::WebPDecoder::new(Cursor::new(data)).is_ok_and(|d| d.is_animated()) {
                return Err("saving animations is not supported".into());
            }
            (webp_still(data)?.0, false)
        }
        Format::Gif => {
            let i = gif_anim(Arc::new(data.to_vec()))?;
            let animated = i.stream.is_some();
            (i, animated)
        }
        _ => (decode_file(path, &mut |_| {})?, false),
    })
}

fn webp_still(data: &[u8]) -> Tagged {
    let mut d = image_webp::WebPDecoder::new(Cursor::new(data)).map_err(|e| e.to_string())?;
    let (w, h) = d.dimensions();
    check_size(w as u64, h as u64)?;
    let icc = d.icc_profile().ok().flatten();
    let orientation = d.exif_metadata().ok().flatten().map_or(1, |e| exif_orientation(&e));
    let alpha = d.has_alpha();
    // zenwebp (SIMD) decodes stills about twice as fast as image-webp.
    let image = match webp_zen(data) {
        Ok(i) => i,
        Err(_) => {
            let mut buf = vec![0; d.output_buffer_size().ok_or("webp too large")?];
            d.read_image(&mut buf).map_err(|e| e.to_string())?;
            let (bgra, _) = to_bgra(buf, w as usize * h as usize, if alpha { 4 } else { 3 })?;
            Image::still(w, h, bgra, alpha)
        }
    };
    Ok((oriented(image, orientation), icc))
}

#[cfg(any(windows, target_os = "macos"))]
pub fn os_decode(path: &Path) -> Result<Image> {
    let (w, h, bgra, alpha) = os::decode(path)?;
    Ok(Image::still(w, h, bgra, alpha))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn os_decode(_path: &Path) -> Result<Image> {
    Err("unsupported format".into())
}

fn options() -> DecoderOptions {
    DecoderOptions::default().set_max_width(65535).set_max_height(65535)
}

pub fn webp_zen(data: &[u8]) -> Result<Image> {
    let (px, w, h) = zenwebp::oneshot::decode_rgba(data).map_err(|e| format!("{e:?}"))?;
    let (bgra, _) = to_bgra(px, w as usize * h as usize, 4)?;
    // Opaque images skip the alpha blend and premultiply passes.
    let alpha = bgra.chunks_exact(4).any(|p| p[3] != 255);
    Ok(Image::still(w, h, bgra, alpha))
}

pub fn webp_old(data: &[u8]) -> Result<Image> {
    webp(data, &mut |_| {})
}

pub fn jpeg(data: &[u8]) -> Result<Image> {
    jpeg_icc(data).map(|d| d.0)
}

/// A decoded image with the color profile its pixels are still in.
type Tagged = Result<(Image, Option<Vec<u8>>)>;

fn jpeg_icc(data: &[u8]) -> Tagged {
    // libjpeg-turbo is faster; anything it declines (CMYK, damaged files) goes to zune.
    #[cfg(not(target_os = "macos"))]
    if let Ok(done) = turbo(data) {
        return Ok(done);
    }
    jpeg_zune(data)
}

/// The Exif block and the ICC profile of a JPEG, read from its marker segments.
#[cfg(not(target_os = "macos"))]
fn jpeg_meta(data: &[u8]) -> (Option<&[u8]>, Option<Vec<u8>>) {
    let (mut exif, mut chunks) = (None, Vec::new());
    let mut i = 2;
    while i + 4 <= data.len() && data[i] == 0xFF {
        let marker = data[i + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        let Some(body) = data.get(i + 4..i + 2 + len) else { break };
        if marker == 0xE1 && body.starts_with(b"Exif\0\0") && exif.is_none() {
            exif = Some(body);
        } else if marker == 0xE2 && body.len() > 14 && body.starts_with(b"ICC_PROFILE\0") {
            chunks.push((body[12], &body[14..]));
        }
        i += 2 + len;
    }
    chunks.sort_by_key(|c| c.0);
    let icc = (!chunks.is_empty()).then(|| chunks.iter().flat_map(|c| c.1.iter().copied()).collect());
    (exif, icc)
}

#[cfg(not(target_os = "macos"))]
fn turbo(data: &[u8]) -> Tagged {
    let mut d = turbojpeg::Decompressor::new().map_err(|e| e.to_string())?;
    let head = d.read_header(data).map_err(|e| e.to_string())?;
    if matches!(head.colorspace, turbojpeg::Colorspace::CMYK | turbojpeg::Colorspace::YCCK) {
        return Err("cmyk".into());
    }
    let (w, h) = (head.width as u32, head.height as u32);
    check_size(w as u64, h as u64)?;
    let mut px = vec![0u8; head.width * head.height * 4];
    let image = turbojpeg::Image { pixels: &mut px[..], width: head.width, pitch: head.width * 4, height: head.height, format: turbojpeg::PixelFormat::BGRA };
    d.decompress(data, image).map_err(|e| e.to_string())?;
    let (exif, icc) = jpeg_meta(data);
    let (w, h, px) = orient(w, h, px, exif.map_or(1, exif_orientation));
    Ok((Image::still(w, h, px, false), icc))
}


fn jpeg_zune(data: &[u8]) -> Tagged {
    let opts = options().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts);
    d.decode_headers().map_err(|e| e.to_string())?;
    let info = d.info().ok_or("bad jpeg header")?;
    let (w, h) = (info.width as u32, info.height as u32);
    check_size(w as u64, h as u64)?;
    let orientation = d.exif().map_or(1, |e| exif_orientation(e));
    let icc = d.icc_profile();
    let px = d.decode().map_err(|e| e.to_string())?;
    if px.len() != w as usize * h as usize * 4 {
        return Err("unexpected jpeg output".into());
    }
    let (w, h, px) = orient(w, h, px, orientation);
    Ok((Image::still(w, h, px, false), icc))
}

pub fn png(data: &[u8]) -> Result<Image> {
    png_icc(data).map(|d| d.0)
}

fn png_reader(data: &[u8]) -> Result<png::Reader<Cursor<&[u8]>>> {
    let mut d = png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: 1 << 31 });
    d.set_transformations(png::Transformations::normalize_to_color8());
    d.set_ignore_text_chunk(true);
    d.read_info().map_err(|e| e.to_string())
}

fn png_icc(data: &[u8]) -> Tagged {
    let mut r = png_reader(data)?;
    let (w, h) = (r.info().width, r.info().height);
    check_size(w as u64, h as u64)?;
    let mut raw = vec![0; r.output_buffer_size().ok_or("png too large")?];
    r.next_frame(&mut raw).map_err(|e| e.to_string())?;
    let channels = r.output_color_type().0.samples();
    let (bgra, mut alpha) = to_bgra(raw, w as usize * h as usize, channels)?;
    if alpha {
        alpha = bgra.chunks_exact(4).any(|p| p[3] != 255);
    }
    let info = r.info();
    let orientation = info.exif_metadata.as_deref().map_or(1, exif_orientation);
    // An sRGB chunk overrides any profile.
    let icc = info.icc_profile.as_deref().filter(|_| info.srgb.is_none()).map(<[u8]>::to_vec);
    let (w, h, bgra) = orient(w, h, bgra, orientation);
    Ok((Image::still(w, h, bgra, alpha), icc))
}

fn bmp(data: &[u8]) -> Result<Image> {
    let mut d = zune_bmp::BmpDecoder::new_with_options(ZCursor::new(data), options());
    d.decode_headers().map_err(|e| format!("{e:?}"))?;
    let (w, h) = d.dimensions().ok_or("bad bmp header")?;
    check_size(w as u64, h as u64)?;
    let raw = d.decode().map_err(|e| format!("{e:?}"))?;
    let n = raw.len() / (w * h);
    let (bgra, alpha) = to_bgra(raw, w * h, n)?;
    Ok(Image::still(w as u32, h as u32, bgra, alpha))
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

struct Bytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Streams a GIF one composited frame at a time, so an animation costs one frame of memory
/// instead of all of them. Restart by building a new player.
pub struct GifPlayer {
    d: gif::Decoder<Cursor<Bytes>>,
    canvas: Vec<u8>,
    w: usize,
    h: usize,
}

impl GifPlayer {
    pub fn new(data: Arc<Vec<u8>>) -> Result<Self> {
        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let d = opts.read_info(Cursor::new(Bytes(data))).map_err(|e| e.to_string())?;
        let (w, h) = (d.width() as usize, d.height() as usize);
        check_size(w as u64, h as u64)?;
        Ok(GifPlayer { d, canvas: vec![0u8; w * h * 4], w, h })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.w as u32, self.h as u32)
    }

    /// The next frame as BGRA with its delay in ms, or None at the end (or on a bad frame).
    pub fn next_frame(&mut self) -> Option<(Vec<u8>, u32)> {
        let (w, h) = (self.w, self.h);
        let f = self.d.read_next_frame().ok()??;
        let (fx, fy, fw, fh) = (f.left as usize, f.top as usize, f.width as usize, f.height as usize);
        let previous = (f.dispose == gif::DisposalMethod::Previous).then(|| self.canvas.clone());
        for y in 0..fh.min(h.saturating_sub(fy)) {
            for x in 0..fw.min(w.saturating_sub(fx)) {
                let s = &f.buffer[(y * fw + x) * 4..][..4];
                if s[3] != 0 {
                    self.canvas[((fy + y) * w + fx + x) * 4..][..4].copy_from_slice(&[s[2], s[1], s[0], s[3]]);
                }
            }
        }
        // Browsers treat very short delays as 100 ms.
        let delay_ms = if f.delay < 2 { 100 } else { f.delay as u32 * 10 };
        let out = self.canvas.clone();
        match f.dispose {
            gif::DisposalMethod::Background => {
                for y in fy.min(h)..(fy + fh).min(h) {
                    self.canvas[(y * w + fx.min(w)) * 4..(y * w + (fx + fw).min(w)) * 4].fill(0);
                }
            }
            gif::DisposalMethod::Previous => {
                if let Some(p) = previous {
                    self.canvas = p;
                }
            }
            _ => {}
        }
        Some((out, delay_ms))
    }

    /// True when at least one more frame follows (header check only, no pixel decode).
    pub fn has_more(&mut self) -> bool {
        matches!(self.d.next_frame_info(), Ok(Some(_)))
    }
}

/// First frame now; later frames are streamed by the viewer through `GifPlayer`.
fn gif_anim(data: Arc<Vec<u8>>) -> Result<Image> {
    let mut p = GifPlayer::new(data.clone())?;
    let (w, h) = p.size();
    let (bgra, delay_ms) = p.next_frame().ok_or("gif has no frames")?;
    let animated = p.has_more();
    Ok(Image {
        width: w,
        height: h,
        frames: vec![Frame { bgra, delay_ms }],
        has_alpha: true,
        complete: true,
        stream: animated.then_some(data),
    })
}

fn partial(width: u32, height: u32, frame: &Frame, has_alpha: bool) -> Image {
    Image {
        width,
        height,
        frames: vec![Frame { bgra: frame.bgra.clone(), delay_ms: frame.delay_ms }],
        has_alpha,
        complete: false,
        stream: None,
    }
}

fn webp(data: &[u8], first: &mut dyn FnMut(Image)) -> Result<Image> {
    let mut d = image_webp::WebPDecoder::new(Cursor::new(data)).map_err(|e| e.to_string())?;
    let (w, h) = d.dimensions();
    check_size(w as u64, h as u64)?;
    let alpha = d.has_alpha();
    let size = d.output_buffer_size().ok_or("webp too large")?;
    let channels = if alpha { 4 } else { 3 };
    let pixels = w as usize * h as usize;
    if !d.is_animated() {
        return webp_still(data).map(managed);
    }
    let count = d.num_frames();
    let mut frames = Vec::new();
    let mut total = 0;
    for i in 0..count {
        let mut buf = vec![0; size];
        let delay = match d.read_frame(&mut buf) {
            Ok(ms) => ms,
            Err(_) if !frames.is_empty() => break,
            Err(e) => return Err(e.to_string()),
        };
        let (bgra, _) = to_bgra(buf, pixels, channels)?;
        total += bgra.len();
        frames.push(Frame { bgra, delay_ms: if delay < 20 { 100 } else { delay } });
        if i == 0 && count > 1 {
            first(partial(w, h, &frames[0], alpha));
        }
        if total > MAX_ANIM_BYTES {
            break;
        }
    }
    Ok(Image { width: w, height: h, frames, has_alpha: alpha, complete: true, stream: None })
}

/// EXIF orientation tag (1..=8) from a TIFF block, with or without the "Exif\0\0" prefix.
pub(crate) fn exif_orientation(e: &[u8]) -> u16 {
    let t = e.strip_prefix(b"Exif\0\0").unwrap_or(e);
    let le = t.starts_with(b"II");
    let u16_at = |o: usize| {
        t.get(o..o.checked_add(2)?).map(|b| {
            let b = [b[0], b[1]];
            if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
        })
    };
    let find = || -> Option<u16> {
        let (hi, lo) = if le { (6, 4) } else { (4, 6) };
        let ifd = ((u16_at(hi)? as usize) << 16) | u16_at(lo)? as usize;
        for i in 0..u16_at(ifd)? as usize {
            let entry = ifd + 2 + i * 12;
            if u16_at(entry)? == 0x0112 {
                return u16_at(entry + 8);
            }
        }
        None
    };
    find().filter(|v| (1..=8).contains(v)).unwrap_or(1)
}

pub(crate) fn orient(w: u32, h: u32, px: Vec<u8>, o: u16) -> (u32, u32, Vec<u8>) {
    if o <= 1 {
        return (w, h, px);
    }
    let (sw, sh) = (w as usize, h as usize);
    let (dw, dh) = if o >= 5 { (sh, sw) } else { (sw, sh) };
    let mut out = vec![0u8; px.len()];
    for y in 0..dh {
        for x in 0..dw {
            let (sx, sy) = match o {
                2 => (sw - 1 - x, y),
                3 => (sw - 1 - x, sh - 1 - y),
                4 => (x, sh - 1 - y),
                5 => (y, x),
                6 => (y, sh - 1 - x),
                7 => (sw - 1 - y, sh - 1 - x),
                _ => (sw - 1 - y, x),
            };
            out[(y * dw + x) * 4..][..4].copy_from_slice(&px[(sy * sw + sx) * 4..][..4]);
        }
    }
    (dw as u32, dh as u32, out)
}

pub struct Info {
    pub width: u32,
    pub height: u32,
    pub format: Format,
    pub bytes: u64,
}

/// Header-only probe: no pixel decode.
pub fn info(path: &Path) -> Result<Info> {
    let data = fs::read(path).map_err(|e| e.to_string())?;
    let format = sniff(&data[..data.len().min(32)], path);
    let dims: Option<(u32, u32)> = match format {
        Format::Jpeg => {
            let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&data[..]), options());
            d.decode_headers().ok().and_then(|_| {
                let rotated = d.exif().is_some_and(|e| exif_orientation(e) >= 5);
                d.info().map(|i| {
                    let (w, h) = (i.width as u32, i.height as u32);
                    if rotated {
                        (h, w)
                    } else {
                        (w, h)
                    }
                })
            })
        }
        Format::Png => png_reader(&data).ok().map(|r| {
            let i = r.info();
            if i.exif_metadata.as_deref().map_or(1, exif_orientation) >= 5 {
                (i.height, i.width)
            } else {
                (i.width, i.height)
            }
        }),
        Format::Gif => (data.len() >= 10).then(|| {
            let n = |o: usize| u16::from_le_bytes([data[o], data[o + 1]]) as u32;
            (n(6), n(8))
        }),
        Format::Webp => image_webp::WebPDecoder::new(Cursor::new(&data[..])).ok().map(|d| d.dimensions()),
        Format::Bmp => {
            let mut d = zune_bmp::BmpDecoder::new_with_options(ZCursor::new(&data[..]), options());
            d.decode_headers().ok().and_then(|_| d.dimensions()).map(|(w, h)| (w as u32, h as u32))
        }
        Format::Os(_) => None,
    };
    let dims = match dims {
        Some(d) => d,
        // HEIC has a built-in header parser for platforms without an OS codec.
        None => os_dimensions(path)
            .or_else(|e| heic::ImageInfo::from_bytes(&data).map(|i| (i.width, i.height)).map_err(|_| e))
            .or_else(|e| match format {
                Format::Os("avif") => avif(&data).map(|i| (i.width, i.height)).map_err(|_| e),
                Format::Os("jxl") => jxl_size(&data).ok_or(e),
                _ => Err(e),
            })?,
    };
    Ok(Info { width: dims.0, height: dims.1, format, bytes: data.len() as u64 })
}

#[cfg(any(windows, target_os = "macos"))]
fn os_dimensions(path: &Path) -> Result<(u32, u32)> {
    os::dimensions(path)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn os_dimensions(_path: &Path) -> Result<(u32, u32)> {
    Err("unsupported or corrupt image".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_rotates_90_clockwise() {
        // 2x1 image [A, B] with orientation 6 becomes 1x2 [A, B] top to bottom.
        let (w, h, out) = orient(2, 1, vec![1, 1, 1, 1, 2, 2, 2, 2], 6);
        assert_eq!((w, h, out[0], out[4]), (1, 2, 1, 2));
    }

    #[test]
    fn exif_both_endians() {
        let le = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        let be = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x08\0\0";
        assert_eq!(exif_orientation(le), 6);
        assert_eq!(exif_orientation(be), 8);
        assert_eq!(exif_orientation(b"junk"), 1);
    }

    #[test]
    fn rgb_to_bgra() {
        assert_eq!(to_bgra(vec![1, 2, 3], 1, 3).unwrap().0, vec![3, 2, 1, 255]);
    }
}

/// HEIC goes through the pure-Rust decoder first (about 2x faster than the Windows codec on a
/// 4K photo, and the only HEIC path on Linux); anything it rejects falls back to the OS codec,
/// which on Windows and macOS hands over the embedded thumbnail first when the file has one.
fn os_decode_with_preview(path: &Path, data: &[u8], kind: &str, first: &mut dyn FnMut(Image)) -> Result<Image> {
    if kind == "heic" {
        if let Ok(o) = heic::DecoderConfig::new().decode(data, heic::PixelLayout::Bgra8) {
            if o.width as u64 * o.height as u64 <= MAX_PIXELS {
                let alpha = o.data.chunks_exact(4).any(|p| p[3] != 255);
                return Ok(Image::still(o.width, o.height, o.data, alpha));
            }
        }
    }
    #[cfg(windows)]
    if let Some((w, h, bgra, alpha)) = os::preview(path) {
        let mut img = Image::still(w, h, bgra, alpha);
        img.complete = false;
        first(img);
    }
    let _ = first;
    os_decode(path)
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
    Ok(Image { width: w, height: h, frames, has_alpha: alpha, complete: true, stream: None })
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

/// The animation of a PNG that has one (an APNG with more than a single frame).
fn png_animated(data: &[u8]) -> Result<Image> {
    let r = png_reader(data)?;
    if r.info().animation_control.is_none_or(|a| a.num_frames < 2) {
        return Err("not animated".into());
    }
    let (icc, srgb) = (r.info().icc_profile.as_deref().map(<[u8]>::to_vec), r.info().srgb.is_some());
    let mut image = apng(data)?;
    if let (Some(icc), false) = (icc, srgb) {
        image.frames.iter_mut().for_each(|f| crate::color::to_srgb(&mut f.bgra, &icc));
    }
    Ok(image)
}

fn jxl_size(data: &[u8]) -> Option<(u32, u32)> {
    let image = jxl_oxide::JxlImage::builder().read(Cursor::new(data)).ok()?;
    Some((image.width(), image.height()))
}

/// Both JPEG decoders on the same bytes, for the tests.
#[doc(hidden)]
pub fn jpeg_both(data: &[u8]) -> (Image, Image) {
    #[cfg(not(target_os = "macos"))]
    return (turbo(data).unwrap().0, jpeg_zune(data).unwrap().0);
    #[cfg(target_os = "macos")]
    (jpeg_zune(data).unwrap().0, jpeg_zune(data).unwrap().0)
}
