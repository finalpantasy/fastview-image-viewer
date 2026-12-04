//! The optional decoder library (AVIF, JPEG XL, animated PNG), loaded on first use. It is
//! looked for next to the program only, never along the system search path.
use crate::decode::{Frame, Image, Result};
use libloading::Library;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

const ABI: u32 = 1;
const MISSING: &str = "format not supported in this build (the fastview_codecs library is missing)";

#[derive(Clone, Copy)]
pub enum Kind {
    Avif = 1,
    Jxl = 2,
    Apng = 3,
}

type Sink = unsafe extern "C" fn(*mut c_void, u32, u32, u8, u32, *const u8, usize);
type Decode = unsafe extern "C" fn(u32, *const u8, usize, *mut c_void, Sink, *mut u8, usize) -> usize;
type Size = unsafe extern "C" fn(*const u8, usize, *mut u32, *mut u32) -> u8;

struct Codecs {
    decode: Decode,
    jxl_size: Size,
    // Keeps the two function pointers valid.
    _library: Library,
}

fn candidates() -> Vec<PathBuf> {
    let name = libloading::library_filename("fastview_codecs");
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).and_then(|p| p.parent().map(PathBuf::from)) else {
        return Vec::new();
    };
    let mut out = vec![dir.join(&name), dir.join("../lib/fastview").join(&name)];
    // Cargo's test programs sit one folder below the library.
    if dir.ends_with("deps") {
        out.push(dir.join("..").join(&name));
    }
    out
}

fn load() -> Option<Codecs> {
    let path = candidates().into_iter().find(|p| p.is_file())?;
    // SAFETY: our own library from the program's folder; the signatures match once the
    // interface number does.
    unsafe {
        let library = Library::new(path).ok()?;
        let abi = *library.get::<unsafe extern "C" fn() -> u32>(b"fv_abi\0").ok()?;
        if abi() != ABI {
            return None;
        }
        let decode = *library.get::<Decode>(b"fv_decode\0").ok()?;
        let jxl_size = *library.get::<Size>(b"fv_jxl_size\0").ok()?;
        Some(Codecs { decode, jxl_size, _library: library })
    }
}

fn codecs() -> Option<&'static Codecs> {
    static CODECS: OnceLock<Option<Codecs>> = OnceLock::new();
    CODECS.get_or_init(load).as_ref()
}

unsafe extern "C" fn collect(ctx: *mut c_void, width: u32, height: u32, has_alpha: u8, delay_ms: u32, bgra: *const u8, len: usize) {
    let image = &mut *ctx.cast::<Image>();
    image.width = width;
    image.height = height;
    image.has_alpha = has_alpha != 0;
    image.frames.push(Frame { bgra: std::slice::from_raw_parts(bgra, len).to_vec(), delay_ms });
}

pub fn decode(kind: Kind, data: &[u8]) -> Result<Image> {
    let codecs = codecs().ok_or(MISSING)?;
    let mut image = Image { width: 0, height: 0, frames: Vec::new(), has_alpha: false, complete: true, stream: None };
    let mut error = [0u8; 200];
    // SAFETY: the buffers outlive the call and `collect` receives the image passed here.
    let n = unsafe { (codecs.decode)(kind as u32, data.as_ptr(), data.len(), (&mut image as *mut Image).cast(), collect, error.as_mut_ptr(), error.len()) };
    if n != 0 {
        return Err(String::from_utf8_lossy(&error[..n.min(error.len())]).into_owned());
    }
    if image.frames.is_empty() {
        return Err("no picture in the file".into());
    }
    Ok(image)
}

/// The message to show when the library could not answer: say so if it is not there.
pub fn why(other: String) -> String {
    if codecs().is_some() { other } else { MISSING.into() }
}

pub fn jxl_size(data: &[u8]) -> Option<(u32, u32)> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: valid buffer and out pointers.
    let ok = unsafe { (codecs()?.jxl_size)(data.as_ptr(), data.len(), &mut w, &mut h) };
    (ok == 1).then_some((w, h))
}
