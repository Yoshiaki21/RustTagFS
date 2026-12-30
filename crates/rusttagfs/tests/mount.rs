//! 実際にマウントして確かめる。/dev/fuse と fusermount3 が必要。
#![cfg(target_os = "linux")]
#![allow(non_snake_case)]

mod common;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use common::{Env, names};
use tagfs_meta::testimg::{jpeg, jpeg_xmp, png, png_xmp, xmp};

#[test]
fn 一覧と中身と属性() {
    let mut e = Env::new();
    let a = png(300, 300, 1, 8192, &[png_xmp(&xmp(&["風景", "海"], true, ""), false)]);
    let b = jpeg(64, 64, 2, 700_000, &[jpeg_xmp(&xmp(&["海"], false, ""))]);
    let c = png(8, 8, 3, 100, &[]);
    e.write("a.png", &a);
    e.write("sub/b.jpg", &b);
    e.write("sub/deep/a.png", &c);
    e.mount();
    assert_eq!(names(&e.mnt("")), ["タグあり", "タグなし"]);
    assert_eq!(names(&e.mnt("タグあり")), ["海", "風景"]);
    assert_eq!(names(&e.mnt("タグあり/海")), ["a.png", "b.jpg"]);
    assert_eq!(names(&e.mnt("タグなし")), ["a (2).png"]);
    for (path, data) in [
        ("タグあり/海/a.png", &a),
        ("タグあり/海/b.jpg", &b),
        ("タグなし/a (2).png", &c),
    ] {
        assert_eq!(&fs::read(e.mnt(path)).unwrap(), data, "{path}");
        assert_eq!(fs::metadata(e.mnt(path)).unwrap().len(), data.len() as u64);
    }
    // 日時は、記録があれば取り込んだときの画像の日時、なければ元ファイルの日時
    let time = |p: PathBuf| fs::metadata(p).unwrap().modified().unwrap();
    assert_eq!(
        time(e.mnt("タグあり/海/a.png")),
        UNIX_EPOCH + Duration::from_nanos(1_767_323_045_123_456_789)
    );
    assert_eq!(time(e.mnt("タグあり/海/b.jpg")), time(e.src("sub/b.jpg")));
    // 同じ画像でも、フォルダが違えば inode が違う
    let inode = |p: &str| fs::metadata(e.mnt(p)).unwrap().ino();
    assert_ne!(inode("タグあり/海/a.png"), inode("タグあり/風景/a.png"));
    for missing in ["x", "タグあり/x", "タグあり/海/x.png", "タグなし/a.png", ".Trash-1000"] {
        assert_eq!(
            fs::metadata(e.mnt(missing)).unwrap_err().kind(),
            ErrorKind::NotFound,
            "{missing}"
        );
    }
    e.stop("-INT");
}

#[test]
fn 中身の書き換えと新しいファイルは拒否する() {
    let mut e = Env::new();
    let a = png(8, 8, 1, 100, &[png_xmp(&xmp(&["海"], true, ""), false)]);
    e.write("a.png", &a);
    e.mount();
    let path = e.mnt("タグあり/海/a.png");
    let errors = [
        fs::write(&path, b"x").unwrap_err(),
        File::create(e.mnt("タグなし/new.png")).unwrap_err(),
    ];
    for err in errors {
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    }
    e.stop("-TERM");
    assert_eq!(fs::read(e.src("a.png")).unwrap(), a);
}

#[test]
fn 五千枚の一覧に抜けと重なりがない() {
    let mut e = Env::new();
    let data = jpeg(8, 8, 1, 10, &[jpeg_xmp(&xmp(&["海"], true, ""))]);
    let want: HashSet<String> = (0..5000)
        .map(|i| format!("とても長い日本語のファイル名_{i:04}.jpg"))
        .collect();
    want.iter().for_each(|n| e.write(n, &data));
    e.mount();
    let got = names(&e.mnt("タグあり/海"));
    assert_eq!(got.len(), 5000);
    assert_eq!(got.into_iter().collect::<HashSet<_>>(), want);
    e.stop("-TERM");
}

#[test]
fn 複数のスレッドから同時に読む() {
    let mut e = Env::new();
    let images: Vec<_> = (0..8)
        .map(|i| jpeg(8, 8, i + 1, 2_000_000, &[jpeg_xmp(&xmp(&["海"], true, ""))]))
        .collect();
    images
        .iter()
        .enumerate()
        .for_each(|(i, d)| e.write(&format!("{i}.jpg"), d));
    e.mount();
    std::thread::scope(|s| {
        for n in 0..16 {
            let (e, images) = (&e, &images);
            s.spawn(move || {
                for i in 0..8 {
                    let i = (i + n) % 8;
                    let mut out = Vec::new();
                    File::open(e.mnt(&format!("タグあり/海/{i}.jpg")))
                        .unwrap()
                        .read_to_end(&mut out)
                        .unwrap();
                    assert!(out == images[i], "{i}");
                }
            });
        }
    });
    e.stop("-TERM");
}

#[test]
fn 開いたままのファイルがあっても終了する() {
    let mut e = Env::new();
    e.write("a.png", &png(8, 8, 1, 100, &[png_xmp(&xmp(&["海"], true, ""), false)]));
    e.mount();
    let open = File::open(e.mnt("タグあり/海/a.png")).unwrap();
    fs::rename(e.mnt("タグあり/海"), e.mnt("タグあり/山")).unwrap();
    e.stop("-TERM");
    drop(open);
    // 開いていて書けなかったタグは、次の起動で書く
    e.mount();
    assert_eq!(names(&e.mnt("タグあり")), ["山"]);
    e.stop("-TERM");
    let m = tagfs_meta::read_metadata(&e.src("a.png")).unwrap();
    assert_eq!(m.subjects, ["山"]);
}

#[test]
fn 危険な組み合わせは拒否する() {
    let mut e = Env::new();
    e.write("a.png", &png(8, 8, 1, 100, &[]));
    fs::create_dir_all(e.src("inside")).unwrap();
    assert!(e.fails(&e.src(""), &e.src("inside")).contains("互いに含まない"));
    assert!(e.fails(&e.src("inside"), &e.src("")).contains("互いに含まない"));
    assert!(e.fails(&e.src("なし"), &e.mnt("")).contains("開けません"));
    let full = e.dir.path().join("full");
    fs::create_dir_all(full.join("x")).unwrap();
    assert!(e.fails(&e.src(""), &full).contains("空ではありません"));
    // 二重起動
    e.mount();
    let other = e.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    assert!(e.fails(&e.src(""), &other).contains("既にマウントされています"));
    e.stop("-TERM");
    // 止めた後は、もう一度起動できる
    e.mount();
    e.stop("-TERM");
}
