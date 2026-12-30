//! 判定のテスト。生成した絵だけを使う。
#![allow(non_snake_case)]

use std::fs;
use std::path::PathBuf;

use tagfs_meta::testimg::{jpeg_segment, png_chunk};
use tagfs_similar::image::imageops::{self, FilterType};
use tagfs_similar::image::{Rgba, RgbaImage};
use tagfs_similar::testimg::{Face, drawing, jpeg, png};
use tagfs_similar::{DecodeError, Features, Limits, Picture, Pixels, candidates, compare, decode};

const WIDTH: u32 = 1216;
const HEIGHT: u32 = 832;
const CANDIDATE: u32 = 32;

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn put(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.path().join(name);
        fs::write(&path, data).unwrap();
        path
    }

    fn read(&self, name: &str, data: &[u8]) -> Picture {
        decode(&self.put(name, data)).unwrap()
    }
}

/// (候補になるか, 同じ画像とみなすか)
fn judge(a: &Picture, b: &Picture) -> (bool, bool) {
    let near = !candidates(&[Features::new(a), Features::new(b)], CANDIDATE).is_empty();
    let d = compare(a, b);
    (near, Limits::default().is_same(d.max, d.shift))
}

#[test]
fn 解像度違いは同じ画像になる() {
    let dir = Dir::new();
    for seed in 1..6 {
        let original = drawing(seed, WIDTH, HEIGHT, Face::Open);
        let base = dir.read("a.png", &png(&original.clone().into()));
        for (percent, filter, quality) in [
            (50, FilterType::Lanczos3, 80),
            (50, FilterType::Triangle, 90),
            (75, FilterType::CatmullRom, 85),
            (33, FilterType::Lanczos3, 80),
            (150, FilterType::Lanczos3, 90),
            (100, FilterType::Nearest, 75),
        ] {
            let other = imageops::resize(&original, WIDTH * percent / 100, HEIGHT * percent / 100, filter);
            let other = dir.read("b.jpg", &jpeg(&other, quality));
            assert_eq!(
                judge(&base, &other),
                (true, true),
                "種{seed} {percent}% {filter:?} {quality}"
            );
            assert_eq!(judge(&other, &base), (true, true));
        }
    }
}

#[test]
fn 差分は候補になるが同じ画像にはならない() {
    let dir = Dir::new();
    for seed in 1..6 {
        let base = dir.read("a.png", &png(&drawing(seed, WIDTH, HEIGHT, Face::Open).into()));
        for face in [Face::Closed, Face::Blush] {
            let other = drawing(seed, WIDTH, HEIGHT, face);
            let half = imageops::resize(&other, WIDTH / 2, HEIGHT / 2, FilterType::Lanczos3);
            for data in [jpeg(&other, 90), jpeg(&half, 80)] {
                assert_eq!(
                    judge(&base, &dir.read("b.jpg", &data)),
                    (true, false),
                    "種{seed} {face:?}"
                );
            }
        }
    }
}

#[test]
fn 別の絵と縦横比の違う絵は候補にならない() {
    let feature = |seed| {
        let pixels = Pixels::Opaque(drawing(seed, 304, 208, Face::Open));
        Features::new(&Picture { pixels, lossless: true })
    };
    let all: Vec<_> = (1..60).map(feature).collect();
    assert_eq!(candidates(&all, CANDIDATE), []);
    let base = all[0];
    let wide = |width| Features { width, ..base };
    assert_eq!(candidates(&[base, wide(309)], CANDIDATE), [(0, 1)]);
    assert_eq!(candidates(&[base, wide(312)], CANDIDATE), []);
    assert_eq!(candidates(&[wide(312), base], CANDIDATE), []);
}

#[test]
fn 透明な画像は両方の背景で比べる() {
    let dir = Dir::new();
    let picture = |inside: [u8; 4]| {
        let image = RgbaImage::from_fn(128, 128, |x, y| {
            if (32..96).contains(&x) && (32..96).contains(&y) {
                Rgba(inside)
            } else {
                Rgba([90, 120, 200, 255])
            }
        });
        dir.read("a.png", &png(&image.into()))
    };
    let clear = picture([0, 0, 0, 0]);
    // 白い背景か黒い背景の、どちらかだけで違って見える
    assert!(!judge(&clear, &picture([255, 255, 255, 255])).1);
    assert!(!judge(&clear, &picture([0, 0, 0, 255])).1);
    // 見えない部分の色だけが違う
    assert!(judge(&clear, &picture([255, 0, 0, 0])).1);
}

#[test]
fn 向きを反映してから比べる() {
    let dir = Dir::new();
    let original = drawing(3, 320, 208, Face::Open);
    let base = dir.read("a.png", &png(&original.clone().into()));
    // 横倒しに保存し、Exif で起こす（向き6: 時計回りに90度）
    let mut turned = jpeg(&imageops::rotate270(&original), 90);
    let exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
    turned.splice(2..2, jpeg_segment(0xE1, exif));
    let turned = dir.read("b.jpg", &turned);
    assert_eq!(turned.size(), (320, 208));
    assert_eq!(judge(&base, &turned), (true, true));
}

#[test]
#[cfg(target_os = "linux")]
fn JXLを展開できる() {
    use std::path::Path;
    use tagfs_similar::image::DynamicImage;

    fn cjxl(from: &Path, to: &Path, args: &[&str]) {
        let done = std::process::Command::new("cjxl")
            .arg(from)
            .arg(to)
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    }

    let dir = Dir::new();
    let original = drawing(4, 640, 416, Face::Open);
    let source = dir.put("a.png", &png(&original.clone().into()));
    let jpeg = dir.put("a.jpg", &jpeg(&original, 90));
    let base = decode(&source).unwrap();
    assert!(base.lossless);
    let to = dir.0.path().join("b.jxl");
    for (from, args, lossless) in [
        (&source, ["-d", "0"], true),
        (&source, ["-d", "1.5"], false),
        // JPEG からの可逆変換でも、元の JPEG で既に劣化している
        (&jpeg, ["-j", "1"], false),
    ] {
        cjxl(from, &to, &args);
        let other = decode(&to).unwrap();
        assert_eq!(other.lossless, lossless, "{args:?}");
        assert_eq!(judge(&base, &other), (true, true), "{args:?}");
        fs::remove_file(&to).unwrap();
    }
    // 透明な JXL
    let mut clear = DynamicImage::from(original).into_rgba8();
    clear.pixels_mut().take(1000).for_each(|p| p.0[3] = 0);
    let source = dir.put("c.png", &png(&clear.into()));
    cjxl(&source, &to, &["-d", "0"]);
    let (a, b) = (decode(&source).unwrap(), decode(&to).unwrap());
    assert!(matches!(b.pixels, Pixels::Transparent(_)));
    assert_eq!(compare(&a, &b).max, 0.0);
    // 途中で切れたもの
    let data = fs::read(&to).unwrap();
    assert!(decode(&dir.put("d.jxl", &data[..data.len() / 2])).is_err());
}

#[test]
fn 比べられない画像() {
    let dir = Dir::new();
    let still = png(&drawing(5, 64, 64, Face::Open).into());
    // IHDR の直後（33バイト目）に、アニメーションの印を入れる
    let mut animated = still.clone();
    animated.splice(33..33, png_chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
    let read = |name: &str, data: &[u8]| decode(&dir.put(name, data)).unwrap_err();
    assert!(matches!(read("a.png", &animated), DecodeError::Animated));
    assert!(matches!(
        read("b.png", &still[..still.len() / 2]),
        DecodeError::Broken(_)
    ));
    assert!(matches!(read("c.jxl", b"text"), DecodeError::Broken(_)));
    let none = dir.0.path().join("ない.png");
    assert!(matches!(decode(&none).unwrap_err(), DecodeError::Io(_)));
}
