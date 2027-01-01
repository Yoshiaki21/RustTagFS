//! 似た画像の判定（指示書11章）。OSに依存しない。
//!
//! 縮小画像から作る知覚ハッシュ（pHash）で候補を絞り、画素の区画ごとの差で確かめる。

mod decode;
#[cfg(any(test, feature = "testimg"))]
pub mod testimg;
mod thumb;

use std::sync::LazyLock;

use image::imageops::{self, FilterType};
use image::{DynamicImage, GrayImage, RgbImage, RgbaImage};
use rayon::prelude::*;

pub use decode::{DecodeError, decode};
pub use image;
pub use thumb::{Look, look, thumbnail};

/// 区画の1辺（画素）
const BLOCK: u32 = 16;
/// 色の偏りを見る、細かい区画の1辺。細い線の違いを薄めないため
const CELL: u32 = 8;
/// pHash を作る縮小画像の1辺と、使う周波数の数
const SMALL: usize = 64;
const LOW: usize = 16;
/// 縦横比の違いの上限
const RATIO: f64 = 0.02;

/// 展開した画像。Exif などの向きは反映してある。
#[derive(Clone, Debug)]
pub struct Picture {
    pub pixels: Pixels,
    /// 画素を変えずに圧縮された形式か
    pub lossless: bool,
}

#[derive(Clone, Debug)]
pub enum Pixels {
    Opaque(RgbImage),
    /// 透明な部分がある画像
    Transparent(RgbaImage),
}

impl Picture {
    pub fn size(&self) -> (u32, u32) {
        match &self.pixels {
            Pixels::Opaque(i) => i.dimensions(),
            Pixels::Transparent(i) => i.dimensions(),
        }
    }

    pub fn into_image(self) -> DynamicImage {
        match self.pixels {
            Pixels::Opaque(i) => i.into(),
            Pixels::Transparent(i) => i.into(),
        }
    }

    /// 背景の明るさを決めて、透明でない画像にする。透明でなければ `None`。
    fn over(&self, back: u8) -> Option<RgbImage> {
        let Pixels::Transparent(i) = &self.pixels else {
            return None;
        };
        let mix = |c: u8, a: u8| {
            let (c, a, b) = (u32::from(c), u32::from(a), u32::from(back));
            ((c * a + b * (255 - a) + 127) / 255) as u8
        };
        let pixels = i.pixels().flat_map(|p| [0, 1, 2].map(|n| mix(p.0[n], p.0[3])));
        RgbImage::from_raw(i.width(), i.height(), pixels.collect())
    }

    /// この背景での見え方。
    fn with_back<T>(&self, back: u8, f: impl FnOnce(&RgbImage) -> T) -> T {
        match (&self.pixels, self.over(back)) {
            (_, Some(i)) => f(&i),
            (Pixels::Opaque(i), None) => f(i),
            (Pixels::Transparent(_), None) => f(&RgbImage::new(1, 1)),
        }
    }
}

/// 候補を絞るための情報。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    pub width: u32,
    pub height: u32,
    pub hash: [u64; 4],
}

impl Features {
    pub fn new(picture: &Picture) -> Self {
        let (width, height) = picture.size();
        Self {
            width,
            height,
            hash: picture.with_back(255, phash),
        }
    }

    pub fn distance(&self, other: &Self) -> u32 {
        self.hash
            .iter()
            .zip(other.hash)
            .map(|(a, b)| (a ^ b).count_ones())
            .sum()
    }

    fn ratio(&self) -> f64 {
        f64::from(self.width) / f64::from(self.height)
    }

    fn is_near(&self, other: &Self, limit: u32) -> bool {
        self.distance(other) <= limit && {
            let (a, b) = (self.ratio(), other.ratio());
            a.max(b) <= a.min(b) * (1.0 + RATIO)
        }
    }
}

/// `cos[u][x]`
static COS: LazyLock<[[f32; SMALL]; LOW]> = LazyLock::new(|| {
    std::array::from_fn(|u| {
        std::array::from_fn(|x| {
            let at = (2 * x + 1) as f32 * u as f32 / (2 * SMALL) as f32;
            (at * std::f32::consts::PI).cos()
        })
    })
});

fn phash(image: &RgbImage) -> [u64; 4] {
    // 先に縮めると、色の変換が速い
    let small = imageops::thumbnail(image, SMALL as u32, SMALL as u32);
    let gray: GrayImage = imageops::grayscale(&small);
    let gray: Vec<f32> = gray.into_raw().into_iter().map(f32::from).collect();
    let mut rows = [[0f32; LOW]; SMALL];
    for (row, line) in rows.iter_mut().zip(gray.as_chunks::<SMALL>().0) {
        for (v, cos) in row.iter_mut().zip(COS.iter()) {
            *v = line.iter().zip(cos).map(|(a, b)| a * b).sum();
        }
    }
    let mut out = [0f32; LOW * LOW];
    for (i, v) in out.iter_mut().enumerate() {
        let (u, x) = (i / LOW, i % LOW);
        *v = rows.iter().zip(&COS[u]).map(|(r, c)| r[x] * c).sum();
    }
    let mut sorted = out;
    sorted.sort_unstable_by(f32::total_cmp);
    let median = f32::midpoint(sorted[out.len() / 2 - 1], sorted[out.len() / 2]);
    let mut hash = [0; 4];
    for (i, v) in out.iter().enumerate() {
        hash[i / 64] |= u64::from(*v > median) << (i % 64);
    }
    hash
}

/// ハッシュの違いが `limit` 以下の組。番号の小さい順に返す。
pub fn candidates(all: &[Features], limit: u32) -> Vec<(usize, usize)> {
    (0..all.len())
        .into_par_iter()
        .flat_map_iter(|a| {
            let near = move |b: &usize| all[a].is_near(&all[*b], limit);
            (a + 1..all.len()).filter(near).map(move |b| (a, b))
        })
        .collect()
}

/// 2枚の画素の違い。
#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    /// 最も違う区画の、画素の差の平均（0〜255）
    pub max: f32,
    /// 最も色が偏った細かい区画（8×8画素）の、平均の色の差。圧縮による劣化は打ち消し合って小さくなり、
    /// 頬の赤みのような淡い差分では大きくなる
    pub shift: f32,
    /// 全体の、画素の差の平均
    pub mean: f32,
    /// 区画ごとの (差, 色の偏り)。左上から横に並ぶ
    pub blocks: Vec<(f32, f32)>,
    pub columns: u32,
}

/// 同じ画像とみなす上限。区画のどれか1つでも超えたら、差分の可能性があるとする。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub max: f32,
    pub shift: f32,
}

impl Default for Limits {
    /// JPEG の劣化や縮小では超えにくく、小さな差分では超える値（docs/似た画像の調査.md）
    fn default() -> Self {
        Self { max: 13.0, shift: 7.0 }
    }
}

impl Limits {
    pub fn is_same(&self, max: f32, shift: f32) -> bool {
        max <= self.max && shift <= self.shift
    }
}

/// 大きい方を小さい方の解像度に縮めて比べる。
pub fn compare(a: &Picture, b: &Picture) -> Difference {
    let area = |p: &Picture| u64::from(p.size().0) * u64::from(p.size().1);
    let (large, small) = if area(a) >= area(b) { (a, b) } else { (b, a) };
    let one = |back| large.with_back(back, |l| small.with_back(back, |s| difference(l, s)));
    let white = one(255);
    let opaque = |p: &Picture| matches!(p.pixels, Pixels::Opaque(_));
    if opaque(a) && opaque(b) {
        return white;
    }
    // 透明な部分は、片方の背景だけでは違いが見えないことがある
    let black = one(0);
    let larger = |(a, b): (&(f32, f32), &(f32, f32))| (a.0.max(b.0), a.1.max(b.1));
    Difference {
        max: white.max.max(black.max),
        shift: white.shift.max(black.shift),
        mean: white.mean.max(black.mean),
        blocks: white.blocks.iter().zip(&black.blocks).map(larger).collect(),
        columns: white.columns,
    }
}

fn difference(large: &RgbImage, small: &RgbImage) -> Difference {
    let (width, height) = small.dimensions();
    let shrunk;
    let large = if large.dimensions() == (width, height) {
        large
    } else {
        shrunk = imageops::resize(large, width, height, FilterType::CatmullRom);
        &shrunk
    };
    // 端の半端な部分は、隣の区画に含める
    let cells = Grid::new(width, height, CELL);
    let mut sums = vec![Sum::default(); cells.len()];
    let line = width as usize * 3;
    let lines = large.as_raw().chunks_exact(line).zip(small.as_raw().chunks_exact(line));
    for (y, (l, s)) in (0..).zip(lines) {
        let row = cells.at(0, y);
        let pixels = l.as_chunks::<3>().0.iter().zip(s.as_chunks::<3>().0);
        for (x, (l, s)) in (0..).zip(pixels) {
            let sum = &mut sums[row + cells.at(x, 0)];
            sum.pixels += 1;
            for c in 0..3 {
                sum.apart += u32::from(l[c].abs_diff(s[c]));
                sum.shift[c] += i32::from(l[c]) - i32::from(s[c]);
            }
        }
    }
    let grid = Grid::new(width, height, BLOCK);
    let mut blocks = vec![(0u32, 0u32, 0f32); grid.len()];
    for (i, sum) in (0..).zip(&sums) {
        let (x, y) = (i % cells.columns, i / cells.columns);
        let b = &mut blocks[grid.at(x * CELL, y * CELL)];
        b.0 += sum.pixels;
        b.1 += sum.apart;
        let shift: u32 = sum.shift.iter().map(|c| c.unsigned_abs()).sum();
        b.2 = b.2.max(shift as f32 / (sum.pixels * 3) as f32);
    }
    let blocks: Vec<(f32, f32)> = blocks
        .into_iter()
        .map(|(n, apart, shift)| (apart as f32 / (n * 3) as f32, shift))
        .collect();
    let total: u64 = sums.iter().map(|s| u64::from(s.apart)).sum();
    let largest = |f: fn(&(f32, f32)) -> f32| blocks.iter().map(f).fold(0.0, f32::max);
    Difference {
        max: largest(|b| b.0),
        shift: largest(|b| b.1),
        mean: (total as f64 / (u64::from(width) * u64::from(height) * 3) as f64) as f32,
        blocks,
        columns: grid.columns,
    }
}

#[derive(Clone, Default)]
struct Sum {
    pixels: u32,
    /// 差の絶対値の合計
    apart: u32,
    /// 色ごとの、符号付きの差の合計
    shift: [i32; 3],
}

/// 画像を同じ大きさの区画に分けたもの。
struct Grid {
    side: u32,
    columns: u32,
    rows: u32,
}

impl Grid {
    fn new(width: u32, height: u32, side: u32) -> Self {
        Self {
            side,
            columns: (width / side).max(1),
            rows: (height / side).max(1),
        }
    }

    fn len(&self) -> usize {
        (self.columns * self.rows) as usize
    }

    /// この画素がある区画の番号。
    fn at(&self, x: u32, y: u32) -> usize {
        ((y / self.side).min(self.rows - 1) * self.columns + (x / self.side).min(self.columns - 1)) as usize
    }
}
