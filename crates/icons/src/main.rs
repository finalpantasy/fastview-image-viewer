//! Renders the icon SVGs in `assets/icon` into every shipped format.
//! Usage: fvicons <assets/icon dir> <out dir>
use std::{fs, path::Path};

fn render(svg: &str, px: u32) -> Vec<u8> {
    let tree = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()).expect("svg");
    let mut pm = resvg::tiny_skia::Pixmap::new(px, px).unwrap();
    let s = px as f32 / tree.size().width();
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(s, s), &mut pm.as_mut());
    pm.take_demultiplied()
}

fn pick<'a>(big: &'a str, small: &'a str, px: u32) -> &'a str {
    if px <= 32 { small } else { big }
}

fn write_png(path: &Path, rgba: &[u8], px: u32) {
    let mut e = png::Encoder::new(fs::File::create(path).unwrap(), px, px);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().unwrap().write_image_data(rgba).unwrap();
}

fn ico_of(svgs: (&str, &str), sizes: &[u32], path: &Path) {
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for &px in sizes {
        let rgba = render(pick(svgs.0, svgs.1, px), px);
        let img = ico::IconImage::from_rgba_data(px, px, rgba);
        dir.add_entry(ico::IconDirEntry::encode(&img).unwrap());
    }
    dir.write(fs::File::create(path).unwrap()).unwrap();
}

fn main() {
    let mut a = std::env::args().skip(1);
    let (src, out) = (a.next().expect("src dir"), a.next().expect("out dir"));
    let rd = |n: &str| fs::read_to_string(Path::new(&src).join(n)).unwrap();
    let (big, small, file) = (rd("fastview.svg"), rd("fastview-small.svg"), rd("filetype.svg"));
    let out = Path::new(&out);
    fs::create_dir_all(out.join("hicolor")).unwrap();
    let sizes = [16, 20, 24, 32, 40, 48, 64, 256];
    ico_of((&big, &small), &sizes, &out.join("fastview.ico"));
    ico_of((&file, &file), &sizes, &out.join("filetype.ico"));
    // Linux hicolor PNGs and the scalable SVG.
    for px in [16, 24, 32, 48, 64, 128, 256, 512] {
        let d = out.join("hicolor").join(format!("{px}x{px}"));
        fs::create_dir_all(&d).unwrap();
        write_png(&d.join("fastview.png"), &render(pick(&big, &small, px), px), px);
    }
    let sc = out.join("hicolor").join("scalable");
    fs::create_dir_all(&sc).unwrap();
    fs::write(sc.join("fastview.svg"), &big).unwrap();
    // macOS .icns
    let mut fam = icns::IconFamily::new();
    for (px, ty) in [
        (16, icns::IconType::RGBA32_16x16),
        (32, icns::IconType::RGBA32_32x32),
        (64, icns::IconType::RGBA32_64x64),
        (128, icns::IconType::RGBA32_128x128),
        (256, icns::IconType::RGBA32_256x256),
        (512, icns::IconType::RGBA32_512x512),
        (1024, icns::IconType::RGBA32_512x512_2x),
    ] {
        let img = icns::Image::from_data(icns::PixelFormat::RGBA, px, px, render(pick(&big, &small, px), px)).unwrap();
        fam.add_icon_with_type(&img, ty).unwrap();
    }
    fam.write(fs::File::create(out.join("fastview.icns")).unwrap()).unwrap();
    // Web: favicon png and a preview sheet for review.
    write_png(&out.join("favicon-32.png"), &render(&small, 32), 32);
    write_png(&out.join("icon-512.png"), &render(&big, 512), 512);
    // Preview: 16/32/256 on light and dark.
    let (w, h) = (640u32, 340u32);
    let mut sheet = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let c: [u8; 4] = if x < w / 2 { [243, 243, 243, 255] } else { [32, 32, 32, 255] };
            sheet[((y * w + x) * 4) as usize..][..4].copy_from_slice(&c);
        }
    }
    let mut blit = |rgba: &[u8], px: u32, ox: u32, oy: u32| {
        for y in 0..px {
            for x in 0..px {
                let s = &rgba[((y * px + x) * 4) as usize..][..4];
                let d = &mut sheet[(((oy + y) * w + ox + x) * 4) as usize..][..4];
                let al = s[3] as f32 / 255.0;
                for k in 0..3 {
                    d[k] = (s[k] as f32 * al + d[k] as f32 * (1.0 - al)) as u8;
                }
            }
        }
    };
    for (half, ox) in [(0u32, 0u32), (1, w / 2)] {
        let _ = half;
        blit(&render(&small, 16), 16, ox + 60, 296);
        blit(&render(&small, 32), 32, ox + 120, 288);
        blit(&render(&big, 256), 256, ox + 32, 16);
    }
    write_png_wh(&out.join("preview.png"), &sheet, w, h);
}

fn write_png_wh(path: &Path, rgba: &[u8], w: u32, h: u32) {
    let mut e = png::Encoder::new(fs::File::create(path).unwrap(), w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().unwrap().write_image_data(rgba).unwrap();
}
