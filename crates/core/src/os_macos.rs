//! ImageIO fallback via the C API (no extra crates).
use crate::decode::Result;
use std::ffi::c_void;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

type Ref = *const c_void;

#[repr(C)]
struct Pair {
    x: f64,
    y: f64,
}
#[repr(C)]
struct Rect {
    origin: Pair,
    size: Pair,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFURLCreateFromFileSystemRepresentation(a: Ref, b: *const u8, n: isize, dir: u8) -> Ref;
    fn CFRelease(r: Ref);
}
#[link(name = "ImageIO", kind = "framework")]
extern "C" {
    fn CGImageSourceCreateWithURL(url: Ref, opts: Ref) -> Ref;
    fn CGImageSourceCreateImageAtIndex(src: Ref, i: usize, opts: Ref) -> Ref;
}
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGImageGetWidth(i: Ref) -> usize;
    fn CGImageGetHeight(i: Ref) -> usize;
    fn CGImageRelease(i: Ref);
    fn CGColorSpaceCreateDeviceRGB() -> Ref;
    fn CGColorSpaceRelease(c: Ref);
    fn CGBitmapContextCreate(d: *mut u8, w: usize, h: usize, bpc: usize, bpr: usize, cs: Ref, info: u32) -> Ref;
    fn CGContextDrawImage(c: Ref, r: Rect, i: Ref);
    fn CGContextRelease(c: Ref);
}

/// kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little = BGRA in memory.
const BGRA_PREMULTIPLIED: u32 = 2 | (2 << 12);

struct Img(Ref);
impl Drop for Img {
    fn drop(&mut self) {
        // SAFETY: owned CGImage.
        unsafe { CGImageRelease(self.0) }
    }
}

fn load(path: &Path) -> Result<Img> {
    let b = path.as_os_str().as_bytes();
    // SAFETY: standard CF create/release pairing.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), b.as_ptr(), b.len() as isize, 0);
        if url.is_null() {
            return Err("bad path".into());
        }
        let src = CGImageSourceCreateWithURL(url, std::ptr::null());
        CFRelease(url);
        if src.is_null() {
            return Err("unsupported image".into());
        }
        let img = CGImageSourceCreateImageAtIndex(src, 0, std::ptr::null());
        CFRelease(src);
        if img.is_null() {
            return Err("unsupported image".into());
        }
        Ok(Img(img))
    }
}

pub fn dimensions(path: &Path) -> Result<(u32, u32)> {
    let img = load(path)?;
    // SAFETY: valid image.
    unsafe { Ok((CGImageGetWidth(img.0) as u32, CGImageGetHeight(img.0) as u32)) }
}

pub fn decode(path: &Path) -> Result<(u32, u32, Vec<u8>, bool)> {
    let img = load(path)?;
    // SAFETY: the context draws into `px` (stride * height) and is released before return.
    unsafe {
        let (w, h) = (CGImageGetWidth(img.0), CGImageGetHeight(img.0));
        if w == 0 || h == 0 || w as u64 * h as u64 > 300_000_000 {
            return Err("unsupported image size".into());
        }
        let mut px = vec![0u8; w * h * 4];
        let cs = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(px.as_mut_ptr(), w, h, 8, w * 4, cs, BGRA_PREMULTIPLIED);
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return Err("cannot create bitmap".into());
        }
        let rect = Rect { origin: Pair { x: 0.0, y: 0.0 }, size: Pair { x: w as f64, y: h as f64 } };
        CGContextDrawImage(ctx, rect, img.0);
        CGContextRelease(ctx);
        // Undo premultiplication so alpha handling matches the other decoders.
        let mut alpha = false;
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            if a != 255 {
                alpha = true;
                if a != 0 {
                    for c in &mut p[..3] {
                        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
        }
        Ok((w as u32, h as u32, px, alpha))
    }
}
