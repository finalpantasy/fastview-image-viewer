use fastview_core::decode::decode_file;
use std::path::PathBuf;

fn data(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

fn load(name: &str) -> fastview_core::decode::Image {
    decode_file(&data(name), &mut |_| {}).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Mean absolute difference between two same-size BGRA buffers.
fn diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.len() as f64
}

#[test]
fn apng_has_every_frame() {
    let i = load("small.apng");
    assert_eq!((i.width, i.height), (64, 48));
    assert!(i.frames.len() >= 4, "frames: {}", i.frames.len());
    assert!(i.frames.iter().all(|f| f.bgra.len() == 64 * 48 * 4 && f.delay_ms >= 20));
    assert_ne!(i.frames[0].bgra, i.frames[3].bgra, "frames should differ");
}

#[test]
fn avif_and_jxl_match_the_jpeg() {
    let jpg = load("small.jpg");
    assert_eq!((jpg.width, jpg.height), (96, 54));
    for name in ["small.avif", "small.jxl"] {
        let i = load(name);
        assert_eq!((i.width, i.height), (96, 54), "{name}");
        let d = diff(&i.frames[0].bgra, &jpg.frames[0].bgra);
        assert!(d < 12.0, "{name} differs from the jpeg by {d}");
    }
}

#[test]
fn jpeg_decoders_agree() {
    // The fast path (libjpeg-turbo) and the fallback (zune) must give the same picture.
    let (a, b) = fastview_core::decode::jpeg_both(&std::fs::read(data("small.jpg")).unwrap());
    assert!(diff(&a.frames[0].bgra, &b.frames[0].bgra) < 2.5);
}
