//! Convert images carrying an ICC profile to sRGB, which is what the window is assumed to be.
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

/// In place on BGRA pixels. Profiles that are already sRGB in practice, and anything we
/// cannot read, leave the pixels alone.
pub fn to_srgb(bgra: &mut [u8], icc: &[u8]) {
    let Ok(profile) = ColorProfile::new_from_slice(icc) else { return };
    if profile.color_space != DataColorSpace::Rgb {
        return;
    }
    let srgb = ColorProfile::new_srgb();
    let Ok(t) = profile.create_transform_8bit(Layout::Rgba, &srgb, Layout::Rgba, TransformOptions::default()) else { return };
    // A profile that moves no probe color by more than one level is not worth a pass.
    let mut probe = Vec::new();
    for r in [0u8, 64, 128, 255] {
        for g in [0u8, 128, 255] {
            for b in [0u8, 128, 255] {
                probe.extend_from_slice(&[r, g, b, 255]);
            }
        }
    }
    let mut out = vec![0u8; probe.len()];
    if t.transform(&probe, &mut out).is_err() || probe.iter().zip(&out).all(|(a, b)| a.abs_diff(*b) <= 1) {
        return;
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let band = (bgra.len() / 4).div_ceil(threads).max(1) * 4;
    std::thread::scope(|scope| {
        for chunk in bgra.chunks_mut(band) {
            let t = &t;
            scope.spawn(move || {
                let (mut src, mut dst) = ([0u8; 4096], [0u8; 4096]);
                for part in chunk.chunks_mut(4096) {
                    let n = part.len();
                    for (s, p) in src[..n].chunks_exact_mut(4).zip(part.chunks_exact(4)) {
                        s.copy_from_slice(&[p[2], p[1], p[0], p[3]]);
                    }
                    if t.transform(&src[..n], &mut dst[..n]).is_ok() {
                        for (p, d) in part.chunks_exact_mut(4).zip(dst[..n].chunks_exact(4)) {
                            p[..3].copy_from_slice(&[d[2], d[1], d[0]]);
                        }
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_p3_changes_colors_and_srgb_does_not() {
        let red = [30u8, 40, 200, 255];
        let mut a = red.to_vec();
        to_srgb(&mut a, &ColorProfile::new_srgb().encode().unwrap());
        assert_eq!(a, red);
        let mut b = red.to_vec();
        to_srgb(&mut b, &ColorProfile::new_display_p3().encode().unwrap());
        assert!(b[2] > red[2], "P3 red is more saturated than sRGB red: {b:?}");
    }
}
