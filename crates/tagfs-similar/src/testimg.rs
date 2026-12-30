//! テスト画像の生成。著作物をリポジトリに入れないため、その場で描く。

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};

/// 目の描き方。ほかがまったく同じ、差分画像を作るためのもの
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Open,
    Closed,
    /// 目は開いたままで、頬だけが淡く赤い
    Blush,
}

/// 種から決まる、輪郭のはっきりした絵。大きさが違っても同じ構図になる。
pub fn drawing(seed: u64, width: u32, height: u32, face: Face) -> RgbImage {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32
    };
    let color = |next: &mut dyn FnMut() -> f32| [next() * 255.0, next() * 255.0, next() * 255.0];
    let (top, bottom) = (color(&mut next), color(&mut next));
    // 位置は高さを1とした値
    let ratio = width as f32 / height as f32;
    let shapes: Vec<_> = (0..14)
        .map(|_| {
            let at = (next() * ratio, next());
            let size = (0.05 + next() * 0.25, 0.05 + next() * 0.25);
            (at, size, next() < 0.5, color(&mut next))
        })
        .collect();
    let center = ratio / 2.0;
    let inside = |x: f32, y: f32, (cx, cy): (f32, f32), (rx, ry): (f32, f32)| {
        ((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2) <= 1.0
    };
    RgbImage::from_fn(width, height, |px, py| {
        let (x, y) = ((px as f32 + 0.5) / height as f32, (py as f32 + 0.5) / height as f32);
        let mut c: [f32; 3] = std::array::from_fn(|i| top[i] * (1.0 - y) + bottom[i] * y);
        for (at, size, round, fill) in &shapes {
            let hit = if *round {
                inside(x, y, *at, *size)
            } else {
                (x - at.0).abs() < size.0 && (y - at.1).abs() < size.1
            };
            if hit {
                c = *fill;
            }
        }
        if inside(x, y, (center, 0.5), (0.2, 0.26)) {
            c = [250.0, 222.0, 205.0];
            for side in [-0.08, 0.08] {
                let eye = (center + side, 0.47);
                if face == Face::Closed {
                    if (x - eye.0).abs() < 0.035 && (y - eye.1).abs() < 0.004 {
                        c = [60.0, 40.0, 40.0];
                    }
                } else if inside(x, y, eye, (0.03, 0.045)) {
                    c = [70.0, 60.0, 160.0];
                }
                let cheek = (center + side, 0.57);
                if face == Face::Blush && inside(x, y, cheek, (0.04, 0.025)) {
                    c = [250.0, 196.0, 184.0];
                }
            }
        }
        Rgb(c.map(|v| v as u8))
    })
}

pub fn jpeg(image: &RgbImage, quality: u8) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(image)
        .expect("メモリへの書き込みは失敗しない");
    out
}

pub fn png(image: &image::DynamicImage) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("メモリへの書き込みは失敗しない");
    out.into_inner()
}
