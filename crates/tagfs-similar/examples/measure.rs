//! 2枚ずつ比べた値を表示する。境目の値を決めるためのもの。
//! 使い方: measure <画像1> <画像2> [<画像1> <画像2> …]

use std::path::Path;

use rayon::prelude::*;
use tagfs_similar::{Features, Limits, compare, decode};

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    let lines: Vec<String> = files
        .par_chunks_exact(2)
        .map(|f| {
            let read = |p: &str| decode(Path::new(p)).unwrap_or_else(|e| panic!("{p}: {e}"));
            let (a, b) = (read(&f[0]), read(&f[1]));
            let d = compare(&a, &b);
            let distance = Features::new(&a).distance(&Features::new(&b));
            let class = if Limits::default().is_same(d.max, d.shift) {
                "A"
            } else {
                "B"
            };
            format!(
                "{distance}\t{:.2}\t{:.2}\t{:.2}\t{class}\t{}\t{}",
                d.mean, d.max, d.shift, f[0], f[1]
            )
        })
        .collect();
    println!("pHash\t平均\t最大\t偏り\t分類\n{}", lines.join("\n"));
}
