//! Rotate, flip and save. Rotating a JPEG only rewrites its EXIF orientation, so the
//! compressed picture is untouched; anything with markup is re-encoded.
use crate::decode::{self, exif_orientation, orient, Format, Image, Result};
use crate::draw::{Canvas, Shape};
use std::borrow::Cow;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

/// Turns to pass to `compose` (the EXIF orientation numbering).
pub const ROTATE_CW: u16 = 6;
pub const ROTATE_CCW: u16 = 8;
pub const FLIP_H: u16 = 2;
pub const FLIP_V: u16 = 4;

/// The single orientation equal to applying `first` and then `then`.
pub fn compose(first: u16, then: u16) -> u16 {
    let grid: Vec<u8> = (0..6u8).flat_map(|i| [i; 4]).collect();
    let (w, h, a) = orient(3, 2, grid.clone(), first);
    let target = orient(w, h, a, then);
    (1..=8).find(|&o| orient(3, 2, grid.clone(), o) == target).unwrap_or(1)
}

/// Where a point of a `w` by `h` image lands after applying orientation `o`.
pub fn map_point((x, y): (f32, f32), w: f32, h: f32, o: u16) -> (f32, f32) {
    match o {
        2 => (w - x, y),
        3 => (w - x, h - y),
        4 => (x, h - y),
        5 => (y, x),
        6 => (h - y, x),
        7 => (h - y, w - x),
        8 => (y, w - x),
        _ => (x, y),
    }
}

/// A copy of a still image with orientation `o` applied.
pub fn transformed(image: &Image, o: u16) -> Image {
    let (w, h, bgra) = orient(image.width, image.height, image.frames[0].bgra.clone(), o);
    Image::still(w, h, bgra, image.has_alpha)
}

/// JPEG marker segments before the picture data: (marker, start of 0xFF, end).
fn segments(data: &[u8]) -> Vec<(u8, usize, usize)> {
    let mut out = Vec::new();
    let mut i = 2;
    while i + 4 <= data.len() && data[i] == 0xFF {
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xDA {
            break;
        }
        let end = i + 2 + u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if end > data.len() || end < i + 4 {
            break;
        }
        out.push((marker, i, end));
        i = end;
    }
    out
}

fn exif_segment(data: &[u8]) -> Option<(usize, usize)> {
    segments(data)
        .into_iter()
        .find(|&(m, s, e)| m == 0xE1 && data[s + 4..e].starts_with(b"Exif\0\0"))
        .map(|(_, s, e)| (s, e))
}

/// Set the orientation tag inside a TIFF block. Other offsets stay valid: when the tag is
/// missing, a new first directory is appended and the header points at it.
fn set_tiff_orientation(tiff: &mut Vec<u8>, value: u16) -> bool {
    let le = tiff.starts_with(b"II");
    if tiff.len() < 8 || !(le || tiff.starts_with(b"MM")) {
        return false;
    }
    let get16 = |t: &[u8], o: usize| {
        t.get(o..o + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
    };
    let put16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
    let put32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
    let b = [tiff[4], tiff[5], tiff[6], tiff[7]];
    let ifd = if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as usize;
    let Some(count) = get16(tiff, ifd).map(usize::from) else { return false };
    let end = ifd + 2 + count * 12;
    if end + 4 > tiff.len() {
        return false;
    }
    if let Some(entry) = (0..count).map(|i| ifd + 2 + i * 12).find(|&e| get16(tiff, e) == Some(0x0112)) {
        tiff[entry + 8..entry + 10].copy_from_slice(&put16(value));
        return true;
    }
    let mut entries: Vec<Vec<u8>> = tiff[ifd + 2..end].chunks_exact(12).map(<[u8]>::to_vec).collect();
    let mut new = Vec::with_capacity(12);
    new.extend_from_slice(&put16(0x0112));
    new.extend_from_slice(&put16(3));
    new.extend_from_slice(&put32(1));
    new.extend_from_slice(&put16(value));
    new.extend_from_slice(&[0, 0]);
    let at = entries.iter().position(|e| get16(e, 0).is_some_and(|t| t > 0x0112)).unwrap_or(entries.len());
    entries.insert(at, new);
    let next = tiff[end..end + 4].to_vec();
    if tiff.len() % 2 == 1 {
        tiff.push(0);
    }
    let offset = tiff.len() as u32;
    tiff.extend_from_slice(&put16(entries.len() as u16));
    entries.iter().for_each(|e| tiff.extend_from_slice(e));
    tiff.extend_from_slice(&next);
    tiff[4..8].copy_from_slice(&put32(offset));
    true
}

/// Rotate or flip a JPEG without touching its compressed data.
pub fn rotate_jpeg(data: &[u8], turn: u16) -> Result<Vec<u8>> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return Err("not a jpeg".into());
    }
    let (start, end, mut tiff) = match exif_segment(data) {
        Some((s, e)) => (s, e, data[s + 10..e].to_vec()),
        None => {
            // A new block goes after the JFIF header when there is one.
            let at = segments(data).first().filter(|s| s.0 == 0xE0).map_or(2, |s| s.2);
            (at, at, b"MM\0*\0\0\0\x08\0\0\0\0\0\0".to_vec())
        }
    };
    let value = compose(exif_orientation(&tiff), turn);
    if !set_tiff_orientation(&mut tiff, value) || tiff.len() + 8 > 0xFFFF {
        return Err("cannot rewrite the EXIF block".into());
    }
    let mut out = data[..start].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&data[end..]);
    Ok(out)
}

/// libjpeg-style quality that matches the file's luminance table, or 92.
pub fn jpeg_quality(data: &[u8]) -> u8 {
    // Sum of the standard luminance table (JPEG annex K), which quality 50 uses as is.
    const BASE_SUM: u32 = 3688;
    for (marker, start, end) in segments(data) {
        let mut t = &data[start + 4..end];
        while marker == 0xDB && t.len() >= 65 {
            let wide = t[0] >> 4 != 0;
            let size = if wide { 129 } else { 65 };
            if t[0] & 15 == 0 && t.len() >= size {
                let sum: u32 = if wide {
                    t[1..size].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]) as u32).sum()
                } else {
                    t[1..size].iter().map(|&v| v as u32).sum()
                };
                let scale = sum as f32 * 100.0 / BASE_SUM as f32;
                let q = if scale <= 100.0 { (200.0 - scale) / 2.0 } else { 5000.0 / scale };
                return q.round().clamp(1.0, 100.0) as u8;
            }
            t = &t[size.min(t.len())..];
        }
    }
    92
}

/// (components, chroma is subsampled) from the frame header.
fn jpeg_layout(data: &[u8]) -> (u8, bool) {
    segments(data)
        .into_iter()
        .find(|&(m, ..)| matches!(m, 0xC0..=0xC2))
        .and_then(|(_, s, e)| {
            let f = &data[s + 4..e];
            Some((*f.get(5)?, f.get(7).is_some_and(|&v| v != 0x11)))
        })
        .unwrap_or((3, true))
}

fn encode_jpeg(source: Option<&[u8]>, image: &Image) -> Result<Vec<u8>> {
    use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
    let (Ok(w), Ok(h)) = (u16::try_from(image.width), u16::try_from(image.height)) else {
        return Err("too large for a jpeg".into());
    };
    let (quality, (components, subsampled)) = source.map_or((92, (3, true)), |s| (jpeg_quality(s), jpeg_layout(s)));
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, quality);
    enc.set_sampling_factor(if subsampled { SamplingFactor::F_2_2 } else { SamplingFactor::F_1_1 });
    if let Some(src) = source {
        for (marker, start, end) in segments(src) {
            let mut body = src[start + 4..end].to_vec();
            // EXIF, XMP and (for RGB sources) the color profile come along.
            if marker == 0xE1 || (marker == 0xE2 && components == 3 && body.starts_with(b"ICC_PROFILE\0")) {
                if body.starts_with(b"Exif\0\0") {
                    // The pixels are already upright.
                    let mut tiff = body.split_off(6);
                    set_tiff_orientation(&mut tiff, 1);
                    body.extend_from_slice(&tiff);
                }
                enc.add_app_segment(marker - 0xE0, body).map_err(|e| e.to_string())?;
            }
        }
    }
    enc.encode(&image.frames[0].bgra, w, h, ColorType::Bgra).map_err(|e| e.to_string())?;
    Ok(out)
}

fn rgb_or_rgba(image: &Image) -> (Vec<u8>, bool) {
    let px = &image.frames[0].bgra;
    if image.has_alpha {
        (px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect(), true)
    } else {
        (px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect(), false)
    }
}

fn encode_png(source: Option<&[u8]>, image: &Image) -> Result<Vec<u8>> {
    let (px, alpha) = rgb_or_rgba(image);
    let mut info = png::Info::with_size(image.width, image.height);
    info.color_type = if alpha { png::ColorType::Rgba } else { png::ColorType::Rgb };
    info.bit_depth = png::BitDepth::Eight;
    if let Some(src) = source {
        let mut d = png::Decoder::new(Cursor::new(src));
        if let Ok(r) = d.read_header_info() {
            // A gray profile would not match RGB pixels.
            if !matches!(r.color_type, png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha) {
                info.icc_profile = r.icc_profile.as_ref().map(|c| Cow::Owned(c.to_vec()));
                info.srgb = r.srgb;
            }
            info.pixel_dims = r.pixel_dims;
            if let Some(exif) = &r.exif_metadata {
                let mut tiff = exif.to_vec();
                set_tiff_orientation(&mut tiff, 1);
                info.exif_metadata = Some(Cow::Owned(tiff));
            }
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::with_info(&mut out, info).map_err(|e| e.to_string())?;
    // Saving blocks the window; the default level takes seconds on large pictures.
    enc.set_compression(png::Compression::Fast);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    w.write_image_data(&px).map_err(|e| e.to_string())?;
    w.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

fn encode_webp(source: &[u8], image: &Image) -> Result<Vec<u8>> {
    use zenwebp::{EncodeRequest, LosslessConfig, LossyConfig, PixelLayout};
    let lossless = source[..source.len().min(64)].windows(4).any(|w| w == b"VP8L");
    let (px, alpha) = rgb_or_rgba(image);
    let layout = if alpha { PixelLayout::Rgba8 } else { PixelLayout::Rgb8 };
    let icc = image_webp::WebPDecoder::new(Cursor::new(source)).ok().and_then(|mut d| d.icc_profile().ok().flatten());
    let (lossy, exact) = (LossyConfig::new().with_quality(92.0), LosslessConfig::new());
    let mut req = if lossless {
        EncodeRequest::lossless(&exact, &px, layout, image.width, image.height)
    } else {
        EncodeRequest::lossy(&lossy, &px, layout, image.width, image.height)
    };
    if let Some(icc) = &icc {
        req = req.with_icc_profile(icc);
    }
    req.encode().map_err(|e| format!("{e:?}"))
}

fn encode_bmp(image: &Image) -> Vec<u8> {
    let (w, h) = (image.width as usize, image.height as usize);
    let size = 54 + w * h * 4;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    for v in [size as u32, 0, 54, 40, w as u32, h as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&[1, 0, 32, 0]);
    out.extend_from_slice(&[0; 24]);
    for row in image.frames[0].bgra.chunks_exact(w * 4).rev() {
        out.extend_from_slice(row);
    }
    out
}

/// What to write for an edited file.
pub struct Output {
    pub bytes: Vec<u8>,
    /// Extension to use; differs from the source's when we cannot write that format.
    pub ext: String,
    pub same_format: bool,
}

/// Apply `turn` and then the markup to the file at `path`.
pub fn render(path: &Path, turn: u16, shapes: &[Shape]) -> Result<Output> {
    let data = fs::read(path).map_err(|e| e.to_string())?;
    let format = decode::sniff(&data[..data.len().min(32)], path);
    let original_ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    // Keep the user's spelling (JPG, jpeg) when it matches the content.
    let keep = |names: &[&str]| {
        let lower = original_ext.to_ascii_lowercase();
        if names.contains(&lower.as_str()) { original_ext.clone() } else { names[0].to_string() }
    };
    const JPEG: &[&str] = &["jpg", "jpeg", "jpe", "jfif"];
    if format == Format::Jpeg && shapes.is_empty() {
        if let Ok(bytes) = rotate_jpeg(&data, turn) {
            return Ok(Output { bytes, ext: keep(JPEG), same_format: true });
        }
    }
    // Pixels in the file's own color space, so the profile we copy still describes them.
    let (mut image, animated) = decode::still_unmanaged(path, &data)?;
    if animated {
        return Err("saving animations is not supported".into());
    }
    if turn > 1 {
        image = transformed(&image, turn);
    }
    if !shapes.is_empty() {
        let (width, height) = (image.width as usize, image.height as usize);
        let mut canvas = Canvas { px: &mut image.frames[0].bgra, width, height };
        shapes.iter().for_each(|s| canvas.shape(s, 1.0, (0.0, 0.0)));
    }
    let (bytes, ext, same_format) = match format {
        Format::Jpeg => (encode_jpeg(Some(&data), &image)?, keep(JPEG), true),
        Format::Png => (encode_png(Some(&data), &image)?, keep(&["png"]), true),
        Format::Webp => (encode_webp(&data, &image)?, keep(&["webp"]), true),
        Format::Bmp => (encode_bmp(&image), keep(&["bmp", "dib"]), true),
        // GIF, HEIC and the rest: we cannot write them, so the edit becomes a PNG.
        _ => (encode_png(None, &image)?, "png".into(), false),
    };
    Ok(Output { bytes, ext, same_format })
}

fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(bytes).and_then(|_| f.sync_all()).inspect_err(|_| {
        let _ = fs::remove_file(path);
    })
}

/// Create "name (edited).ext", "name (edited 2).ext", ... next to `path`. Never overwrites.
pub fn save_copy(path: &Path, out: &Output) -> Result<PathBuf> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    for n in 1..10_000 {
        let tag = if n == 1 { "edited".to_string() } else { format!("edited {n}") };
        let target = path.with_file_name(format!("{stem} ({tag}).{}", out.ext));
        match write_new(&target, &out.bytes) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("too many edited copies".into())
}

/// Replace `path`: the new bytes are written beside it first, then `recycle` moves the
/// original to the Recycle Bin or Trash, then the new file takes its name. The original is
/// never overwritten in place.
pub fn save_over(path: &Path, out: &Output, recycle: impl FnOnce(&Path) -> bool) -> Result<()> {
    if !out.same_format {
        return Err("cannot write this format".into());
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.fastview-{}.tmp", std::process::id()));
    write_new(&temp, &out.bytes).map_err(|e| e.to_string())?;
    if !recycle(path) {
        let _ = fs::remove_file(&temp);
        return Err("could not move the original to the Recycle Bin".into());
    }
    // The original is safe in the bin; if this fails the edit stays in the temp file.
    fs::rename(&temp, path).map_err(|e| format!("saved as {}: {e}", temp.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fastview-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// 24x17, not a multiple of the chroma block in one direction.
    fn sample() -> Image {
        let bgra = (0..24 * 17).flat_map(|i| [(i * 7) as u8, (i / 3) as u8, (i % 251) as u8, 255]).collect();
        Image::still(24, 17, bgra, false)
    }

    fn pixels(jpeg: &[u8]) -> (u32, u32, Vec<u8>) {
        let i = decode::jpeg(jpeg).unwrap();
        (i.width, i.height, i.frames[0].bgra.clone())
    }

    #[test]
    fn four_lossless_rotations_are_pixel_exact() {
        let original = encode_jpeg(None, &sample()).unwrap();
        let start = pixels(&original);
        for turn in [ROTATE_CW, ROTATE_CCW] {
            let mut data = original.clone();
            for i in 1..=4 {
                data = rotate_jpeg(&data, turn).unwrap();
                let now = pixels(&data);
                assert_eq!((now.0, now.1), if i % 2 == 1 { (17, 24) } else { (24, 17) });
                // The compressed picture is byte for byte the same.
                assert!(data.ends_with(&original[original.len() - 200..]));
            }
            assert_eq!(pixels(&data), start);
        }
        let once = rotate_jpeg(&original, ROTATE_CW).unwrap();
        assert_eq!(pixels(&once), orient(24, 17, start.2.clone(), 6));
    }

    #[test]
    fn orientation_tag_is_added_to_exif_that_lacks_it() {
        // One entry (Software tag 0x0131) and no orientation.
        let mut tiff = b"II*\0\x08\0\0\0\x01\0\x31\x01\x02\0\x01\0\0\0a\0\0\0\0\0\0\0".to_vec();
        assert!(set_tiff_orientation(&mut tiff, 6));
        assert_eq!(exif_orientation(&tiff), 6);
    }

    #[test]
    fn composing_turns() {
        assert_eq!(compose(1, ROTATE_CW), 6);
        assert_eq!(compose(ROTATE_CW, ROTATE_CCW), 1);
        assert_eq!(compose(ROTATE_CW, ROTATE_CW), 3);
        for o in 1..=8 {
            assert_eq!(compose(compose(o, FLIP_H), FLIP_H), o);
        }
    }

    #[test]
    fn quality_estimate_follows_the_encoder() {
        for q in [50u8, 75, 92] {
            let mut out = Vec::new();
            jpeg_encoder::Encoder::new(&mut out, q).encode(&[128; 64 * 3], 8, 8, jpeg_encoder::ColorType::Rgb).unwrap();
            assert!(jpeg_quality(&out).abs_diff(q) <= 1, "{q} estimated as {}", jpeg_quality(&out));
        }
    }

    #[test]
    fn copies_are_numbered_and_never_overwrite() {
        let d = dir("copy");
        let source = d.join("photo.JPG");
        fs::write(&source, encode_jpeg(None, &sample()).unwrap()).unwrap();
        let out = render(&source, ROTATE_CW, &[]).unwrap();
        let a = save_copy(&source, &out).unwrap();
        let b = save_copy(&source, &out).unwrap();
        assert_eq!(a.file_name().unwrap(), "photo (edited).JPG");
        assert_eq!(b.file_name().unwrap(), "photo (edited 2).JPG");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn saving_over_recycles_the_original_and_keeps_it_on_failure() {
        let d = dir("over");
        let source = d.join("a.png");
        fs::write(&source, encode_png(None, &sample()).unwrap()).unwrap();
        let before = fs::read(&source).unwrap();
        let out = render(&source, ROTATE_CW, &[]).unwrap();
        assert!(save_over(&source, &out, |_| false).is_err());
        assert_eq!(fs::read(&source).unwrap(), before);
        let bin = d.join("recycled");
        save_over(&source, &out, |p| fs::rename(p, &bin).is_ok()).unwrap();
        assert_eq!(fs::read(&bin).unwrap(), before);
        let after = decode::png(&fs::read(&source).unwrap()).unwrap();
        assert_eq!((after.width, after.height), (17, 24));
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2, "no temp file left");
        let _ = fs::remove_dir_all(&d);
    }
}
