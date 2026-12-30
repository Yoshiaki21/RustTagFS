//! 判定の速度を測るための画像を作る。すべて違う絵の JPEG（2720×1536）にする。
//! 使い方: similar_bench <空のフォルダ> [枚数]
//! 続けて `rusttagfs similar --scan-only <フォルダ>` を実行し、ログの時間を見る。

use std::path::PathBuf;

use rayon::prelude::*;
use tagfs_similar::testimg::{Face, drawing, jpeg};

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("フォルダを指定してください"));
    let count: u64 = args
        .next()
        .map_or(22_000, |n| n.parse().expect("枚数は数字で指定してください"));
    std::fs::create_dir_all(&dir).expect("フォルダを作れません");
    (0..count).into_par_iter().for_each(|i| {
        // 100枚に1枚は、前の画像の差分にする
        let (seed, face) = if i % 100 == 99 {
            (i - 1, Face::Closed)
        } else {
            (i, Face::Open)
        };
        // 小さく描いてから拡大し、作る時間を減らす
        let image = drawing(seed, 680, 384, face);
        let filter = tagfs_similar::image::imageops::FilterType::Triangle;
        let image = tagfs_similar::image::imageops::resize(&image, 2720, 1536, filter);
        std::fs::write(dir.join(format!("{i}.jpg")), jpeg(&image, 90)).expect("書けません");
    });
}
