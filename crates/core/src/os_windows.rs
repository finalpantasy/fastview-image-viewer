//! WIC fallback: HEIC, AVIF, JXL, TIFF, ICO, RAW through whatever codecs are installed.
use crate::decode::Result;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;

fn err(e: windows::core::Error) -> String {
    format!("Windows codec: {}", e.message())
}

fn frame(path: &Path) -> Result<IWICBitmapFrameDecode> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: COM is initialized per thread before use; `wide` outlives the call.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        factory()?
            .CreateDecoderFromFilename(PCWSTR(wide.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .and_then(|d| d.GetFrame(0))
            .map_err(err)
    }
}

unsafe fn factory() -> Result<IWICImagingFactory> {
    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(err)
}

pub fn dimensions(path: &Path) -> Result<(u32, u32)> {
    let frame = frame(path)?;
    let (mut w, mut h) = (0, 0);
    // SAFETY: valid out pointers.
    unsafe { frame.GetSize(&mut w, &mut h).map_err(err)? };
    Ok((w, h))
}

pub fn decode(path: &Path) -> Result<(u32, u32, Vec<u8>, bool)> {
    let frame = frame(path)?;
    // SAFETY: the buffer is stride * height bytes.
    unsafe {
        let conv = factory()?.CreateFormatConverter().map_err(err)?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .map_err(err)?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h).map_err(err)?;
        if w == 0 || h == 0 || w as u64 * h as u64 > 300_000_000 {
            return Err("unsupported image size".into());
        }
        let mut px = vec![0u8; w as usize * h as usize * 4];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(err)?;
        let alpha = px.chunks_exact(4).any(|p| p[3] != 255);
        Ok((w, h, px, alpha))
    }
}

fn to_bgra(src: &IWICBitmapSource, factory: &IWICImagingFactory) -> Result<(u32, u32, Vec<u8>, bool)> {
    // SAFETY: the buffer is stride * height bytes.
    unsafe {
        let conv = factory.CreateFormatConverter().map_err(err)?;
        conv.Initialize(src, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .map_err(err)?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h).map_err(err)?;
        if w == 0 || h == 0 || w as u64 * h as u64 > 300_000_000 {
            return Err("unsupported image size".into());
        }
        let mut px = vec![0u8; w as usize * h as usize * 4];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(err)?;
        let alpha = px.chunks_exact(4).any(|p| p[3] != 255);
        Ok((w, h, px, alpha))
    }
}

/// Embedded thumbnail or preview (HEIC phone photos carry one): decodes in a few ms, so it
/// can be on screen long before the full HEVC decode finishes. Returns the small image.
pub fn preview(path: &Path) -> Option<(u32, u32, Vec<u8>, bool)> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: COM is initialized per thread before use; `wide` outlives the call.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let f = factory().ok()?;
        let d = f
            .CreateDecoderFromFilename(PCWSTR(wide.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let src = d.GetThumbnail().ok().or_else(|| d.GetPreview().ok())?;
        let r = to_bgra(&src, &f).ok();
        r
    }
}
