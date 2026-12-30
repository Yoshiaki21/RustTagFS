//! 実際のソフト（ExifTool・cjxl・ImageMagick）が作った画像を読めることを確かめる。
//! これらのコマンドがない環境では失敗する（黙って飛ばさない）。
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::Command;

use tagfs_meta::{Format, XmpKind, body_hash, read_metadata, testimg};

fn run(dir: &Path, cmd: &str, args: &[&str]) {
    let out = Command::new(cmd)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("{cmd}: {e}"));
    assert!(
        out.status.success(),
        "{cmd} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn 実際のソフトが書いた画像を読む() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("a.png"), testimg::png(123, 77, 1, 8192, &[])).unwrap();
    run(d, "convert", &["a.png", "-quality", "90", "a.jpg"]);
    // 生のコードストリーム、コンテナ、JPEGからの可逆変換
    run(d, "cjxl", &["a.png", "raw.jxl", "-d", "1", "--container=0"]);
    run(d, "cjxl", &["a.png", "box.jxl", "-d", "1", "--container=1"]);
    run(d, "cjxl", &["a.jpg", "jbrd.jxl", "--lossless_jpeg=1"]);
    let files = [
        ("a.png", Format::Png),
        ("a.jpg", Format::Jpeg),
        ("raw.jxl", Format::Jxl),
        ("box.jxl", Format::Jxl),
        ("jbrd.jxl", Format::Jxl),
    ];
    assert_eq!(
        body_hash(&d.join("raw.jxl")).unwrap(),
        body_hash(&d.join("box.jxl")).unwrap()
    );
    for (name, format) in files {
        let path = d.join(name);
        let before = (read_metadata(&path).unwrap(), body_hash(&path).unwrap());
        assert_eq!(
            (before.0.info.format, before.0.info.width, before.0.info.height),
            (format, 123, 77),
            "{name}"
        );
        run(
            d,
            "exiftool",
            &[
                "-q",
                "-m",
                "-overwrite_original",
                "-XMP-dc:Subject=風景",
                "-XMP-dc:Subject=海",
                name,
            ],
        );
        let after = read_metadata(&path).unwrap();
        assert_eq!(after.subjects, ["風景", "海"], "{name}");
        assert_eq!(after.xmp_kind, XmpKind::Plain, "{name}");
        assert_eq!(after.info, before.0.info, "{name}");
        assert_eq!(body_hash(&path).unwrap(), before.1, "{name}");
    }
    // cjxl は、タグの付いた JPEG を変換すると XMP を圧縮して入れる（brob）
    run(
        d,
        "cjxl",
        &["a.jpg", "brob.jxl", "--lossless_jpeg=1", "--compress_boxes=1"],
    );
    let m = read_metadata(&d.join("brob.jxl")).unwrap();
    assert_eq!(
        (m.subjects, m.xmp_kind),
        (vec!["風景".to_owned(), "海".to_owned()], XmpKind::Compressed)
    );
}
