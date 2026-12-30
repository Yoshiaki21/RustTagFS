//! 起動時間の計測。画像を生成し、初回・2回目以降の起動時間を出す。
//!
//! 使い方: `cargo run --release --example scan_bench -- <作業フォルダ> [枚数]`
//! 作業フォルダは空か、存在しないこと。終わっても消さない。

use std::fs::{self, File};
use std::path::Path;

use rayon::prelude::*;
use tagfs_core::{Library, StartReport};
use tagfs_meta::testimg::{jpeg, jpeg_xmp, jxl_box, jxl_codestream, jxl_container, noise, png_chunk, png_xmp, xmp};

const BODY: usize = 300_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().ok_or("作業フォルダを指定してください")?;
    let count: usize = args.next().map_or(Ok(22_000), |s| s.parse())?;
    let (src, db) = (Path::new(&dir).join("src"), Path::new(&dir).join("tagfs.db"));
    if src.exists() || db.exists() {
        return Err("作業フォルダが空ではありません".into());
    }
    for i in 0..40 {
        fs::create_dir_all(src.join(format!("ジャンル{i}")))?;
    }
    (0..count).into_par_iter().try_for_each(|i| generate(&src, i))?;
    println!("{count} 枚を生成しました");
    show("初回（ディスクから）", &open(&src, &db)?);
    fs::remove_file(&db)?;
    show("初回（キャッシュあり）", &open(&src, &db)?);
    for n in 2..=4 {
        show(&format!("{n}回目"), &open(&src, &db)?);
    }
    println!("DBの大きさ: {:.1} MB", fs::metadata(&db)?.len() as f64 / 1e6);
    Ok(())
}

fn open(src: &Path, db: &Path) -> tagfs_core::Result<StartReport> {
    Library::open(src, db, Path::new("exiftool")).map(|(_, r)| r)
}

fn show(name: &str, r: &StartReport) {
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    let parts = [r.load_time, r.scan_time, r.read_time, r.save_time, r.index_time].map(ms);
    let [load, scan, read, save, index] = parts;
    println!(
        "{name}: 合計 {:.0}ms（DB読込 {load:.0} / 走査 {scan:.0} / 画像 {read:.0} / DB保存 {save:.0} / 索引 {index:.0}） {}枚中{}枚を読んだ",
        parts.iter().sum::<f64>(),
        r.images,
        r.read
    );
}

/// 5千枚のタグを1つ含み、XMP にプロンプト相当の文章を持つ画像を作る。
fn generate(src: &Path, i: usize) -> std::io::Result<()> {
    let seed = i as u64 + 1;
    let tag = if i.is_multiple_of(4) {
        "人物".to_owned()
    } else {
        format!("タグ{}", i % 97)
    };
    let second = format!("分類{}", i % 13);
    let prompt = format!(
        "<dc:description>{}</dc:description>",
        "masterpiece, landscape, ".repeat(60)
    );
    let packet = xmp(&[&tag, &second], i.is_multiple_of(2), &prompt);
    let (ext, data) = match i % 10 {
        0..=5 => ("png", fake_png(seed, &packet)),
        6..=8 => ("jpg", jpeg(1024, 1024, seed, BODY, &[jpeg_xmp(&packet)])),
        _ => {
            let boxes = [jxl_box(b"xml ", &packet), jxl_box(b"jxlc", &jxl_codestream(seed, BODY))];
            ("jxl", jxl_container(&boxes))
        }
    };
    let path = src
        .join(format!("ジャンル{}", i % 40))
        .join(format!("image_{i:05}.{ext}"));
    fs::write(&path, data)?;
    evict(&File::open(&path)?)
}

/// 構造だけが正しい PNG。圧縮の時間を省くため、IDAT にはでたらめな値を入れる。
fn fake_png(seed: u64, packet: &[u8]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(png_chunk(b"IHDR", &[0, 0, 4, 0, 0, 0, 4, 0, 8, 2, 0, 0, 0]));
    out.extend(png_xmp(packet, false));
    noise(seed, BODY)
        .chunks(8192)
        .for_each(|c| out.extend(png_chunk(b"IDAT", c)));
    out.extend(png_chunk(b"IEND", b""));
    out
}

/// 初回の計測のため、書いた内容をディスクに移してキャッシュから追い出す。
#[cfg(target_os = "linux")]
fn evict(file: &File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    file.sync_data()?;
    // SAFETY: 開いているファイルの番号を渡すだけで、メモリには触れない
    match unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) } {
        0 => Ok(()),
        e => Err(std::io::Error::from_raw_os_error(e)),
    }
}

#[cfg(not(target_os = "linux"))]
fn evict(_file: &File) -> std::io::Result<()> {
    Ok(())
}
